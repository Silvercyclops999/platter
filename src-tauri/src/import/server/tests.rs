//! The connected account kept in step by the Bridge, with a faked service,
//! server and link between them. No real network.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};
use wiremock::matchers::{any, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::device::{AtServer, Courier, DeviceDeps, Me, Miss, SILENT_MS, Side};
use super::host::{self, Host, HostDeps, Who};
use super::*;
use crate::artistinfo::http::fake::FakeHttp;
use crate::artistinfo::limit::Limiter;
use crate::db::DbHandle;
use crate::error::{AppError, AppResult};
use crate::import::account::api::{Endpoints, REFRESH_ACCOUNT};
use crate::import::account::{AccountImport, CLIENT_ACCOUNT, Config, Deps};
use crate::import::bring::{AppGetter, Bring, BringDeps, Server};
use crate::lidarr::request_tests::{Rig, rig};
use crate::lidarr::waves::{Waves, WavesDeps};
use crate::likes::LikeRemote;
use crate::plex::keychain::{MemoryStore, TokenStore};
use crate::plex::token::Token;
use crate::playlists::PlaylistRemote;
use crate::social::follows::FollowedArtist;

const CLIENT: &str = "0123456789abcdef0123456789abcdef";
const START: i64 = 1_800_000_000_000;
const MINUTE: i64 = 60_000;
const NORTHLIGHT: &str = "a935f555-aeec-4f43-a831-88d09029d46b";

/// The server's likes and playlists, one for everybody.
#[derive(Default)]
struct Plex {
    liked: Mutex<Vec<String>>,
    /// Id, name, songs.
    lists: Mutex<Vec<(String, String, Vec<String>)>>,
}

impl Plex {
    fn liked(&self) -> Vec<String> {
        let mut v = self.liked.lock().clone();
        v.sort();
        v
    }
    fn make(&self, name: &str, ids: &[String]) -> String {
        let mut l = self.lists.lock();
        let id = format!("pl{}", l.len() + 1);
        l.push((id.clone(), name.into(), ids.to_vec()));
        id
    }
    fn fill(&self, id: &str, ids: &[String]) -> AppResult<()> {
        let mut l = self.lists.lock();
        l.iter_mut().find(|p| p.0 == id).ok_or_else(|| AppError::NotFound("playlist".into()))?.2.extend(ids.to_vec());
        Ok(())
    }
}

#[async_trait]
impl LikeRemote for Plex {
    async fn online(&self) -> bool {
        true
    }
    async fn set_liked(&self, id: &str, liked: bool) -> AppResult<()> {
        let mut l = self.liked.lock();
        l.retain(|x| x != id);
        if liked {
            l.push(id.into());
        }
        Ok(())
    }
}

#[async_trait]
impl PlaylistRemote for Plex {
    async fn online(&self) -> bool {
        true
    }
    async fn create(&self, title: &str, ids: &[String]) -> AppResult<String> {
        Ok(self.make(title, ids))
    }
    async fn add(&self, id: &str, ids: &[String]) -> AppResult<()> {
        self.fill(id, ids)
    }
    async fn remove(&self, _: &str, _: &str) -> AppResult<()> {
        Ok(())
    }
    async fn move_item(&self, _: &str, _: &str, _: Option<&str>) -> AppResult<()> {
        Ok(())
    }
    async fn update(&self, _: &str, _: Option<&str>, _: Option<&str>) -> AppResult<()> {
        Ok(())
    }
    async fn poster(&self, _: &str, _: Vec<u8>, _: &str) -> AppResult<()> {
        Ok(())
    }
    async fn delete(&self, _: &str) -> AppResult<()> {
        Ok(())
    }
    async fn fetch(&self, id: &str) -> AppResult<(crate::model::Playlist, Vec<crate::db::source::PlaylistEntry>)> {
        let l = self.lists.lock();
        let (_, name, songs) = l.iter().find(|p| p.0 == id).ok_or_else(|| AppError::NotFound("playlist".into()))?;
        let p = crate::model::Playlist {
            id: id.into(),
            title: name.clone(),
            smart: false,
            track_count: songs.len() as u32,
            duration_ms: 0,
            thumb: None,
            summary: None,
            updated_at: Some(1),
        };
        let rows = songs.iter().enumerate().map(|(i, t)| crate::db::source::PlaylistEntry { track_id: t.clone(), item_id: Some(format!("{id}-{i}")) }).collect();
        Ok((p, rows))
    }
}

/// A device's way to the same server.
#[async_trait]
impl Server for Plex {
    async fn like(&self, ids: Vec<String>) -> AppResult<Vec<String>> {
        for id in &ids {
            self.set_liked(id, true).await?;
        }
        Ok(ids)
    }
    async fn unlike(&self, ids: Vec<String>) -> AppResult<()> {
        self.liked.lock().retain(|x| !ids.contains(x));
        Ok(())
    }
    async fn create(&self, name: &str, ids: Vec<String>) -> AppResult<String> {
        Ok(self.make(name, &ids))
    }
    async fn add(&self, id: &str, ids: Vec<String>) -> AppResult<()> {
        self.fill(id, &ids)
    }
    async fn take(&self, _: &str, _: Vec<String>) -> AppResult<()> {
        Ok(())
    }
}

struct Quiet;
impl crate::plex::state::EventSink for Quiet {
    fn emit(&self, _: &str, _: Value) {}
}
impl crate::social::Notifier for Quiet {
    fn notify(&self, _: &str, _: &str) {}
}

struct Is(Mutex<Option<(String, String)>>);
impl Is {
    fn sam() -> Arc<Self> {
        Arc::new(Is(Mutex::new(Some(("sam".into(), "home".into())))))
    }
}
#[async_trait]
impl Who for Is {
    async fn user(&self) -> Option<String> {
        self.0.lock().clone().map(|w| w.0)
    }
    async fn server(&self) -> Option<String> {
        self.0.lock().clone().map(|w| w.1)
    }
}
#[async_trait]
impl Me for Is {
    async fn plex(&self) -> Option<(String, String)> {
        self.0.lock().clone()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Link {
    Fine,
    /// Nothing gets there.
    Down,
    /// It gets there, and the answer is lost.
    NoAnswer,
}

/// The link between one device and the Bridge.
struct Post {
    host: Host,
    link: Mutex<Link>,
    /// The Bridge is new enough.
    can: bool,
    known: AtomicBool,
    hidden: AtomicBool,
    line: Mutex<Option<Line>>,
    heard: AtomicI64,
    asks: AtomicI64,
}

impl Post {
    /// The Bridge's status arrives.
    fn status(&self, now: i64) {
        *self.line.lock() = self.host.line();
        self.heard.store(now, Ordering::SeqCst);
    }
}

#[async_trait]
impl Courier for Post {
    fn known(&self) -> bool {
        self.known.load(Ordering::SeqCst)
    }
    fn hidden(&self, _: &str) -> bool {
        self.hidden.load(Ordering::SeqCst)
    }
    fn hiding(&self) -> bool {
        self.hidden.load(Ordering::SeqCst)
    }
    fn sides(&self) -> Vec<Side> {
        if !self.can || !self.known() || self.hidden("") {
            return Vec::new();
        }
        vec![Side { link: "l1".into(), name: "TheServer".into(), last_heard: self.heard.load(Ordering::SeqCst), said_at: self.heard.load(Ordering::SeqCst), online: true, line: self.line.lock().clone() }]
    }
    async fn ask(&self, _: &str, ask: Request) -> Result<Value, Miss> {
        self.asks.fetch_add(1, Ordering::SeqCst);
        let how = *self.link.lock();
        if how == Link::Down {
            return Err(Miss::NotSent("No network.".into()));
        }
        // It goes over the wire as JSON.
        let ask: Request = serde_json::from_value(serde_json::to_value(ask).unwrap()).unwrap();
        let r = self.host.answer(ask).await;
        match (how, r) {
            (Link::NoAnswer, _) => Err(Miss::NoAnswer),
            (_, Ok(v)) => Ok(v),
            (_, Err(e)) => Err(Miss::Refused(e.message())),
        }
    }
    fn note(&self, _: &str, line: Option<Line>) {
        *self.line.lock() = line;
    }
    async fn news(&self) {
        std::future::pending::<()>().await
    }
}

struct Home {
    service: MockServer,
    plex: Arc<Plex>,
    host: Host,
    host_keys: Arc<MemoryStore>,
    who: Arc<Is>,
    clock: Arc<AtomicI64>,
    r: Rig,
}

struct Device {
    db: DbHandle,
    keys: Arc<MemoryStore>,
    at: AtServer,
    account: AccountImport,
    bring: Bring,
    post: Arc<Post>,
    me: Arc<Is>,
    followed: Arc<Mutex<Vec<FollowedArtist>>>,
    _dir: tempfile::TempDir,
}

/// Two songs by Northlight.
fn library(db: &DbHandle) {
    db.write(|c| {
        for (id, title) in [("t1", "Dawn"), ("t2", "Dusk")] {
            c.execute(
                "INSERT INTO tracks (id, title, album_id, album_title, artist_id, artist_title, duration_ms, part_key, src)
                 VALUES (?1, ?2, 'a1', 'First Light', 'ar1', 'Northlight', 200000, '/p/' || ?1, 'aaaaaaaa')",
                [id, title],
            )?;
        }
        crate::identity::index::rebuild(c)?;
        Ok(())
    })
    .unwrap();
}

fn song(title: &str) -> Value {
    let t = json!({ "type": "track", "name": title, "artists": [{ "name": "Northlight" }], "album": { "name": "First Light" },
        "duration_ms": 200_000, "uri": format!("x:track:{title}"), "external_ids": {} });
    json!({ "added_at": "2026-01-01T00:00:00Z", "is_local": false, "item": t.clone(), "track": t })
}

async fn answers(s: &MockServer, p: &str, body: Value) {
    Mock::given(method("GET")).and(path(format!("/v1{p}"))).respond_with(ResponseTemplate::new(200).set_body_json(body)).mount(s).await;
}

/// The account: Dawn and Gone liked, Evening with Dawn and Dusk, and
/// Northlight followed.
async fn service() -> MockServer {
    let s = MockServer::start().await;
    let token = json!({ "access_token": "acc", "token_type": "Bearer", "expires_in": 3600, "scope": crate::import::account::api::SCOPES });
    Mock::given(method("POST")).and(path("/api/token")).respond_with(ResponseTemplate::new(200).set_body_json(token)).mount(&s).await;
    answers(&s, "/me", json!({ "id": "me", "display_name": "Sam" })).await;
    answers(&s, "/me/tracks", json!({ "items": [song("Dawn"), song("Gone")], "next": null, "total": 2 })).await;
    answers(&s, "/me/albums", json!({ "items": [], "next": null, "total": 0 })).await;
    let list = json!({ "id": "p1", "name": "Evening", "owner": { "id": "me" }, "collaborative": false, "items": { "href": "", "total": 0 } });
    answers(&s, "/me/playlists", json!({ "items": [list], "next": null, "total": 1 })).await;
    answers(&s, "/playlists/p1/items", json!({ "items": [song("Dawn"), song("Dusk")], "next": null, "total": 2 })).await;
    let fan = json!({ "id": "n1", "name": "Northlight", "external_urls": { "web": "https://music.example/artist/n1" } });
    answers(&s, "/me/following", json!({ "artists": { "items": [fan], "next": null, "total": 1 } })).await;
    s
}

async fn home() -> Home {
    let service = service().await;
    let r = rig();
    library(&r.db);
    let clock = Arc::new(AtomicI64::new(START));
    let plex = Arc::new(Plex::default());
    let who = Is::sam();
    let mb = Arc::new(FakeHttp::new());
    mb.route("artist%2Fn1", 200, &json!({ "relations": [{ "artist": { "id": NORTHLIGHT } }] }).to_string());
    let host_keys = Arc::new(MemoryStore::new());
    let host = Host::new(HostDeps {
        db: r.db.clone(),
        keys: host_keys.clone(),
        web: Arc::new(crate::web::ReqwestWeb::new().unwrap()),
        lidarr: r.lidarr.clone(),
        waves: waves(&r),
        likes: plex.clone(),
        playlists: plex.clone(),
        who: who.clone(),
        mb,
        limiter: Arc::new(Limiter::per_second(1000.0)),
        clock: clock_of(&clock),
        ends: ends(&service),
        lidarr_on: Arc::new(|| true),
    });
    Home { service, plex, host, host_keys, who, clock, r }
}

fn waves(r: &Rig) -> Waves {
    Waves::new(WavesDeps { lidarr: r.lidarr.clone(), notifier: Arc::new(Quiet), day_of: Arc::new(|_| 100), hidden: Arc::new(Vec::new), utc_offset: None })
}

fn clock_of(c: &Arc<AtomicI64>) -> Arc<dyn Fn() -> i64 + Send + Sync> {
    let c = c.clone();
    Arc::new(move || c.load(Ordering::SeqCst))
}

fn ends(s: &MockServer) -> Endpoints {
    Endpoints { accounts: s.uri(), api: format!("{}/v1", s.uri()) }
}

/// A Bridge's half on its own database, for the link's tests: the service
/// can't be reached, and it's `sam` on `home` in Plex.
pub(crate) fn bare_host(db: &DbHandle, keys: Arc<MemoryStore>, lidarr: &crate::lidarr::Lidarr) -> Host {
    let plex = Arc::new(Plex::default());
    Host::new(HostDeps {
        db: db.clone(),
        keys,
        web: Arc::new(crate::web::ReqwestWeb::new().unwrap()),
        lidarr: lidarr.clone(),
        waves: Waves::new(WavesDeps { lidarr: lidarr.clone(), notifier: Arc::new(Quiet), day_of: Arc::new(|_| 100), hidden: Arc::new(Vec::new), utc_offset: None }),
        likes: plex.clone(),
        playlists: plex,
        who: Is::sam(),
        mb: Arc::new(FakeHttp::new()),
        limiter: Arc::new(Limiter::per_second(1000.0)),
        clock: Arc::new(|| crate::db::queries::now_s() * 1000),
        ends: Endpoints { accounts: "http://127.0.0.1:9".into(), api: "http://127.0.0.1:9/v1".into() },
        lidarr_on: Arc::new(|| true),
    })
}

pub(crate) fn a_handover(id: &str, user: &str, refresh: &str) -> Handover {
    Handover { refresh: refresh.into(), plex_user: user.into(), ..handover(id, crate::db::queries::now_s() * 1000 + GOOD_FOR_MS) }
}

impl Home {
    /// The library is read, then a round.
    async fn round(&self) {
        self.host.library_read();
        self.host.round().await;
    }

    fn now(&self) -> i64 {
        self.clock.load(Ordering::SeqCst)
    }

    fn later(&self, ms: i64) {
        self.clock.fetch_add(ms, Ordering::SeqCst);
    }

    /// A device linked to the Bridge (one too old to help when not `can`).
    fn device(&self, can: bool) -> Device {
        let dir = tempfile::tempdir().unwrap();
        let db = DbHandle::open(dir.path().join("d.db")).unwrap();
        library(&db);
        let keys = Arc::new(MemoryStore::new());
        let cfg = db.clone();
        let account = AccountImport::new(Deps {
            web: Arc::new(crate::web::ReqwestWeb::new().unwrap()),
            keys: keys.clone(),
            db: db.clone(),
            events: Arc::new(Quiet),
            open: Arc::new(|_: &str| Ok(())),
            config: Arc::new(move || Config { enabled: true, ..Config::from_settings(&crate::settings::load(&cfg)) }),
            clock: clock_of(&self.clock),
            ends: ends(&self.service),
            sign_in_wait: std::time::Duration::from_secs(5),
        });
        let bring = Bring::new(BringDeps {
            db: db.clone(),
            server: self.plex.clone(),
            getter: Arc::new(AppGetter { lidarr: self.r.lidarr.clone(), waves: waves(&self.r) }),
            clock_ms: clock_of(&self.clock),
        });
        let post = Arc::new(Post {
            host: self.host.clone(),
            link: Mutex::new(Link::Fine),
            can,
            known: AtomicBool::new(true),
            hidden: AtomicBool::new(false),
            line: Mutex::new(self.host.line()),
            heard: AtomicI64::new(self.now()),
            asks: Default::default(),
        });
        let me = Is::sam();
        let followed: Arc<Mutex<Vec<FollowedArtist>>> = Arc::default();
        let f = followed.clone();
        let at = AtServer::new(DeviceDeps {
            db: db.clone(),
            account: account.clone(),
            bring: bring.clone(),
            courier: post.clone(),
            me: me.clone(),
            shared: self.r.lidarr.shared().clone(),
            follow: Arc::new(move |a| {
                f.lock().push(a);
                Ok(true)
            }),
            events: Arc::new(Quiet),
            clock: clock_of(&self.clock),
        });
        Device { db, keys, at, account, bring, post, me, followed, _dir: dir }
    }

    fn held(&self) -> Option<String> {
        refresh(&self.host_keys)
    }
}

fn refresh(keys: &MemoryStore) -> Option<String> {
    keys.get(REFRESH_ACCOUNT).unwrap().map(|t| t.expose().to_string())
}

impl Device {
    /// Signed in just now.
    fn signs_in(&self, token: &str, at: i64) {
        self.keys.set(CLIENT_ACCOUNT, &Token::new(CLIENT).unwrap()).unwrap();
        self.keys.set(REFRESH_ACCOUNT, &Token::new(token).unwrap()).unwrap();
        self.db
            .write(|c| {
                kv_set(c, crate::import::account::SIGNED_KEY, &at.to_string())?;
                crate::import::bring::mark_brought(c, SOURCE, at)
            })
            .unwrap();
    }

    /// Whether the account's music counts on this device.
    fn counts(&self) -> bool {
        !self.db.read(crate::import::bring::brought).unwrap().is_empty()
    }

    fn token(&self) -> Option<String> {
        refresh(&self.keys)
    }

    async fn state(&self) -> String {
        self.at.account_status().await["state"].as_str().unwrap_or_default().to_string()
    }
}

#[tokio::test]
async fn the_bridge_takes_the_account_over_and_brings_it_in() {
    let h = home().await;
    let d = h.device(true);
    d.signs_in("one", START);
    assert!(d.at.hand_over().await.unwrap());

    // One holder: the device's copy is gone.
    assert_eq!((d.token(), h.held().as_deref()), (None, Some("one")));
    h.round().await;
    assert_eq!(h.plex.liked(), ["t1"]);
    assert_eq!(*h.plex.lists.lock(), [("pl1".to_string(), "Evening".to_string(), vec!["t1".to_string(), "t2".to_string()])]);
    // Again changes nothing.
    h.round().await;
    assert_eq!(h.plex.lists.lock().len(), 1);

    // The device that signed in and one that never did show the same.
    let phone = h.device(true);
    d.post.status(h.now());
    for x in [&d, &phone] {
        let a = x.at.account_status().await;
        assert_eq!((a["state"].as_str(), a["name"].as_str()), (Some("connected"), Some("Sam")), "{a}");
        assert_eq!(a["server"], json!({ "name": "TheServer", "keeps": true, "silentSince": null }));
        let b = x.at.bring_status().await.unwrap();
        assert_eq!((b["summary"]["liked"]["total"].as_u64(), b["summary"]["liked"]["found"].as_u64()), (Some(2), Some(1)), "{b}");
        assert_eq!(b["lists"][0]["name"], "Evening");
    }
    // The page is kept for a while: looking again doesn't ask again.
    let asks = phone.post.asks.load(Ordering::SeqCst);
    phone.at.bring_status().await.unwrap();
    phone.at.account_status().await;
    assert_eq!(phone.post.asks.load(Ordering::SeqCst), asks);
}

#[tokio::test]
async fn a_bridge_out_of_reach_leaves_the_sign_in_here() {
    let h = home().await;
    let d = h.device(true);
    *d.post.link.lock() = Link::Down;
    d.signs_in("one", START);
    assert!(d.at.hand_over().await.is_err());
    assert_eq!((d.token().as_deref(), h.held()), (Some("one"), None));
    // This device reads it in the meantime.
    d.at.read().await.unwrap();
    d.at.keep_up().await;
    d.bring.adopt(SOURCE).await.unwrap();
    assert_eq!(h.plex.liked(), ["t1"]);
    assert!(d.at.account_status().await.get("server").is_none());

    // Back in reach, it goes over, and the playlist made here is that one.
    *d.post.link.lock() = Link::Fine;
    d.at.keep_up().await;
    assert_eq!((d.token(), h.held().as_deref()), (None, Some("one")));
    h.round().await;
    assert_eq!(h.plex.lists.lock().len(), 1);
}

#[tokio::test]
async fn a_lost_answer_never_has_two_readers() {
    let h = home().await;
    let d = h.device(true);
    *d.post.link.lock() = Link::NoAnswer;
    d.signs_in("one", START);
    assert!(!d.at.hand_over().await.unwrap());
    assert_eq!(h.held().as_deref(), Some("one"));
    // It isn't known yet who has it, so this device keeps off.
    let before = h.service.received_requests().await.unwrap().len();
    d.account.read().await;
    assert_eq!(h.service.received_requests().await.unwrap().len(), before);

    // The Bridge's next status tells.
    d.post.status(h.now());
    d.at.keep_up().await;
    assert_eq!(d.token(), None);
    assert_eq!(d.state().await, "connected");
}

#[tokio::test]
async fn a_handover_that_never_arrived_runs_out_and_is_refused_later() {
    let h = home().await;
    let d = h.device(true);
    // Lost on the way: the Bridge can't say who it is, so it took nothing.
    *h.who.0.lock() = None;
    *d.post.link.lock() = Link::NoAnswer;
    d.signs_in("one", START);
    assert!(!d.at.hand_over().await.unwrap());
    h.later(GOOD_FOR_MS + 2 * MINUTE);
    assert!(!d.at.hand_over().await.unwrap());
    // Nothing heard from the Bridge since: it may still have it.
    d.account.read().await;
    assert!(h.service.received_requests().await.unwrap().is_empty());
    d.post.status(h.now());
    assert!(!d.at.hand_over().await.unwrap());
    // It hasn't, so this device goes on by itself.
    d.account.read().await;
    assert_eq!(d.state().await, "connected");
    assert!(d.db.read(|c| Ok(c.query_row("SELECT count(*) FROM import_likes", [], |r| r.get::<_, i64>(0))?)).unwrap() > 0);

    *h.who.0.lock() = Some(("sam".into(), "home".into()));
    let late = handover("late", h.now() - 1);
    let e = h.host.answer(Request::Take { handover: Box::new(late) }).await.unwrap_err();
    assert_eq!(e.message(), host::TOO_LATE);
    assert!(!h.host.holding());
}

fn handover(id: &str, good_until: i64) -> Handover {
    Handover {
        id: id.into(),
        good_until,
        signed_in_at: START,
        client_id: CLIENT.into(),
        refresh: "x".into(),
        plex_user: "sam".into(),
        plex_server: "home".into(),
        prefs: Prefs::default(),
        prefs_at: 0,
        kept: Kept::default(),
    }
}

#[tokio::test]
async fn of_two_sign_ins_the_newest_stays() {
    let h = home().await;
    let (a, b) = (h.device(true), h.device(true));
    a.signs_in("older", START - 5 * MINUTE);
    b.signs_in("newer", START);
    assert!(b.at.hand_over().await.unwrap());
    assert!(a.at.hand_over().await.unwrap());
    assert_eq!(h.held().as_deref(), Some("newer"));
    assert_eq!((a.token(), b.token()), (None, None));
}

#[tokio::test]
async fn a_sign_in_that_stopped_working_shows_everywhere_and_a_new_one_mends_it() {
    let h = home().await;
    let d = h.device(true);
    d.signs_in("one", START);
    d.at.hand_over().await.unwrap();
    h.service.reset().await;
    let no = json!({ "error": "invalid_grant" });
    Mock::given(method("POST")).and(path("/api/token")).respond_with(ResponseTemplate::new(400).set_body_json(no)).mount(&h.service).await;
    h.round().await;
    let phone = h.device(true);
    d.post.status(h.now());
    assert_eq!((d.state().await, phone.state().await), ("expired".to_string(), "expired".to_string()));

    // Signed in again on the phone, which goes over like the first.
    phone.signs_in("two", START + MINUTE);
    assert!(phone.at.hand_over().await.unwrap());
    assert_eq!(h.held().as_deref(), Some("two"));
    d.post.status(h.now());
    assert_eq!(d.state().await, "connected");
}

#[tokio::test]
async fn a_bridge_quiet_for_a_day_is_said_to_be() {
    let h = home().await;
    let d = h.device(true);
    d.signs_in("one", START);
    d.at.hand_over().await.unwrap();
    h.round().await;
    d.at.bring_status().await.unwrap();
    *d.post.link.lock() = Link::Down;
    h.later(SILENT_MS + MINUTE);
    let a = d.at.account_status().await;
    assert_eq!(a["server"]["silentSince"], json!(START), "{a}");
    // What it last showed still shows.
    let b = d.at.bring_status().await.unwrap();
    assert_eq!(b["lists"][0]["name"], "Evening");
    // Only one try goes out for a page opened again and again.
    let asks = d.post.asks.load(Ordering::SeqCst);
    d.at.account_status().await;
    assert_eq!(d.post.asks.load(Ordering::SeqCst), asks);
}

#[tokio::test]
async fn without_a_bridge_that_can_this_device_runs_it() {
    let h = home().await;
    let d = h.device(false);
    d.signs_in("one", START);
    assert!(!d.at.hand_over().await.unwrap());
    d.at.read().await.unwrap();
    d.at.keep_up().await;
    assert_eq!(d.token().as_deref(), Some("one"));
    assert_eq!(d.state().await, "connected");
    d.bring.adopt(SOURCE).await.unwrap();
    assert_eq!(d.at.bring_status().await.unwrap()["summary"]["liked"]["total"], 2);
}

#[tokio::test]
async fn signing_out_on_any_device_signs_the_bridge_out() {
    let h = home().await;
    let d = h.device(true);
    d.signs_in("one", START);
    d.at.hand_over().await.unwrap();
    let phone = h.device(true);
    // Not reached: nothing is said to be signed out.
    *phone.post.link.lock() = Link::Down;
    assert!(phone.at.sign_out().await.is_err());
    assert_eq!(h.held().as_deref(), Some("one"));

    *phone.post.link.lock() = Link::Fine;
    phone.at.sign_out().await.unwrap();
    assert_eq!(h.held(), None);
    d.post.status(h.now());
    d.at.keep_up().await;
    assert_eq!(d.state().await, "signedOut");
    // And it does nothing more.
    let liked = h.plex.liked();
    h.round().await;
    assert_eq!(h.plex.liked(), liked);
    assert!(h.plex.liked().is_empty());
}

#[tokio::test]
async fn another_plex_user_or_server_is_refused_and_this_device_goes_on() {
    for (who, why) in [(("kim", "home"), host::OTHER_USER), (("sam", "cabin"), host::OTHER_SERVER)] {
        let h = home().await;
        let d = h.device(true);
        *d.me.0.lock() = Some((who.0.into(), who.1.into()));
        d.signs_in("one", START);
        assert!(d.at.hand_over().await.is_err());
        assert_eq!((d.token().as_deref(), h.held()), (Some("one"), None));
        assert_eq!(d.at.account_status().await["serverSaid"], why);
        // Not asked over and over.
        let asks = d.post.asks.load(Ordering::SeqCst);
        d.at.keep_up().await;
        assert_eq!(d.post.asks.load(Ordering::SeqCst), asks);
        d.at.read().await.unwrap();
        assert_eq!(d.state().await, "connected");
    }
}

#[tokio::test]
async fn a_follow_the_bridge_found_is_taken_once() {
    let h = home().await;
    let d = h.device(true);
    d.signs_in("one", START);
    d.at.hand_over().await.unwrap();
    h.round().await;
    d.at.keep_up().await;
    assert_eq!(d.followed.lock().iter().map(|f| f.mbid.clone().unwrap()).collect::<Vec<_>>(), [NORTHLIGHT]);
    // Unfollowed since: neither device follows them again.
    let phone = h.device(true);
    h.later(61 * MINUTE);
    h.round().await;
    d.at.keep_up().await;
    phone.at.keep_up().await;
    assert_eq!((d.followed.lock().len(), phone.followed.lock().len()), (1, 0));
}

#[tokio::test]
async fn a_playlist_the_server_has_is_filled_and_not_made_again() {
    let h = home().await;
    // Made by another device that handed nothing over: Dawn, and one of the user's.
    let id = h.plex.make("Evening", &["t1".to_string()]);
    let other = h.plex.make("Evening", &["x1".to_string(), "x2".to_string(), "x3".to_string(), "t1".to_string()]);
    h.r.db
        .write(|c| {
            for (p, songs) in [(&other, vec!["x1", "x2", "x3", "t1"]), (&id, vec!["t1"])] {
                c.execute("INSERT INTO playlists (id, title) VALUES (?1, 'Evening')", [p])?;
                for (i, s) in songs.iter().enumerate() {
                    c.execute("INSERT INTO playlist_items (playlist_id, position, track_id) VALUES (?1, ?2, ?3)", rusqlite::params![p, i as i64, s])?;
                }
            }
            Ok(())
        })
        .unwrap();
    let d = h.device(true);
    d.signs_in("one", START);
    d.at.hand_over().await.unwrap();
    h.round().await;
    let lists = h.plex.lists.lock().clone();
    assert_eq!(lists.len(), 2, "{lists:?}");
    assert_eq!(lists[0].2, ["t1", "t2"], "the one that's mostly this list");
    assert_eq!(lists[1].2.len(), 4, "a different playlist of the same name is left alone");
}

#[tokio::test]
async fn nothing_is_read_before_the_bridge_knows_the_library() {
    let h = home().await;
    // Not read since the account came over, so a playlist made a moment
    // before isn't known here.
    let d = h.device(true);
    d.signs_in("one", START);
    h.host.library_read();
    h.later(MINUTE);
    d.at.hand_over().await.unwrap();
    h.host.round().await;
    assert!(h.service.received_requests().await.unwrap().is_empty());
    tokio::time::timeout(std::time::Duration::from_secs(1), h.host.wants_library()).await.unwrap();

    let h = home().await;
    h.r.db.write(|c| Ok(c.execute("DELETE FROM tracks", [])?)).unwrap();
    let d = h.device(true);
    d.signs_in("one", START);
    d.at.hand_over().await.unwrap();
    h.round().await;
    assert!(h.service.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_sign_out_wins_over_a_handover_under_way() {
    let h = home().await;
    let (a, b) = (h.device(true), h.device(true));
    // Taken, and the answer lost; signed out on another device before the
    // first one hears of it.
    *a.post.link.lock() = Link::NoAnswer;
    a.signs_in("one", START);
    a.at.hand_over().await.unwrap();
    assert!(!a.counts(), "it steps aside while it isn't known");
    b.post.status(h.now());
    h.later(4 * MINUTE);
    b.at.sign_out().await.unwrap();
    assert_eq!(h.held(), None);
    *a.post.link.lock() = Link::Fine;
    assert!(!a.at.hand_over().await.unwrap());
    assert_eq!((a.token(), h.held(), h.host.holding()), (None, None, false));

    // A third with a sign-in from before is signed out too, not in again.
    let c = h.device(true);
    c.signs_in("old", START - MINUTE);
    assert!(!c.at.hand_over().await.unwrap());
    assert_eq!((c.token(), h.held()), (None, None));
    // A new sign-in is a new start.
    a.signs_in("new", h.now());
    assert!(a.at.hand_over().await.unwrap());

    // Signing out on the device whose handover got no answer reaches the Bridge.
    let h = home().await;
    let d = h.device(true);
    *d.post.link.lock() = Link::NoAnswer;
    d.signs_in("one", START);
    d.at.hand_over().await.unwrap();
    assert!(d.at.sign_out().await.is_err(), "not known to have worked, so not said");
    *d.post.link.lock() = Link::Fine;
    d.at.sign_out().await.unwrap();
    assert_eq!((d.token(), h.held()), (None, None));
}

#[tokio::test]
async fn signing_in_again_during_a_handover_keeps_the_new_sign_in() {
    let h = home().await;
    let d = h.device(true);
    *d.post.link.lock() = Link::NoAnswer;
    d.signs_in("one", START);
    d.at.hand_over().await.unwrap();
    d.post.status(h.now());
    *d.post.link.lock() = Link::Fine;
    d.signs_in("two", START + MINUTE);
    assert!(d.at.hand_over().await.unwrap());
    assert_eq!((d.token(), h.held().as_deref()), (None, Some("two")));
}

#[tokio::test]
async fn an_unanswered_handover_is_sent_twice_at_most() {
    let h = home().await;
    let d = h.device(true);
    *h.who.0.lock() = None;
    *d.post.link.lock() = Link::NoAnswer;
    d.signs_in("one", START);
    for _ in 0..60 {
        d.at.keep_up().await;
        h.later(MINUTE);
    }
    assert_eq!(d.post.asks.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn nothing_goes_to_the_server_before_the_user_brings_it_over() {
    let h = home().await;
    let d = h.device(true);
    d.signs_in("one", START);
    d.db.write(|c| Ok(c.execute("DELETE FROM import_bring_sources", [])?)).unwrap();
    d.at.hand_over().await.unwrap();
    h.round().await;
    assert!(h.plex.liked().is_empty() && h.plex.lists.lock().is_empty());
    let st = d.at.adopt(SOURCE).await.unwrap();
    assert_eq!(st["summary"]["liked"]["total"], 2, "{st}");
    h.round().await;
    assert_eq!((h.plex.liked().len(), h.plex.lists.lock().len()), (1, 1));
}

#[tokio::test]
async fn signing_in_brings_the_music_over_with_nothing_else_to_press() {
    let fresh = |d: &Device| d.db.write(|c| Ok(c.execute("DELETE FROM import_bring_sources", [])?)).unwrap();
    let here = |h: &Home| (h.plex.liked().len(), h.plex.lists.lock().len());
    // Without a server that can, from here.
    let h = home().await;
    let d = h.device(false);
    d.signs_in("one", START);
    fresh(&d);
    assert!(!d.at.signed_in().await.unwrap());
    d.at.read_here().await;
    assert_eq!(here(&h), (1, 1));
    // A like taken off in Platter stays off after signing in again.
    h.plex.liked.lock().clear();
    h.later(MINUTE);
    d.at.signed_in().await.unwrap();
    d.at.read_here().await;
    d.bring.pass().await;
    assert!(h.plex.liked().is_empty());

    // Another device of the user's doesn't do it over: what was taken off
    // since is only known on the first.
    let other = h.device(false);
    other.signs_in("two", START + MINUTE);
    fresh(&other);
    other.at.signed_in().await.unwrap();
    other.at.read_here().await;
    other.bring.pass().await;
    assert!(h.plex.liked().is_empty());
    assert!(!other.counts(), "the page offers it with a button");
    // Nor one that can't know, but sees the playlists there.
    other.at.0.d.shared.remove(BROUGHT_KEY).unwrap();
    other.db.write(|c| Ok(c.execute("INSERT INTO playlists (id, title) VALUES ('p9', 'Evening')", [])?)).unwrap();
    other.at.signed_in().await.unwrap();
    other.at.read_here().await;
    assert!(h.plex.liked().is_empty() && !other.counts());

    // With one, from there.
    let h = home().await;
    let d = h.device(true);
    d.signs_in("one", START);
    fresh(&d);
    assert!(d.at.signed_in().await.unwrap());
    h.round().await;
    assert_eq!(here(&h), (1, 1));
    assert_eq!(d.at.0.d.shared.get::<bool>(BROUGHT_KEY), Some(true));
}

#[tokio::test]
async fn a_first_read_cut_off_still_brings_the_music_over_later() {
    let h = home().await;
    let d = h.device(false);
    d.signs_in("one", START);
    d.db.write(|c| Ok(c.execute("DELETE FROM import_bring_sources", [])?)).unwrap();
    d.at.signed_in().await.unwrap();
    // The service answers with an error. Nobody is told it came over.
    Mock::given(any()).respond_with(ResponseTemplate::new(500)).with_priority(1).up_to_n_times(1).mount(&h.service).await;
    d.at.read_here().await;
    assert_eq!(h.service.received_requests().await.unwrap().len(), 1);
    assert_eq!(d.account.status().last_read, None);
    d.at.keep_up().await;
    assert!(h.plex.liked().is_empty());
    assert_eq!(d.at.0.d.shared.get::<bool>(BROUGHT_KEY), None);
    // The hourly look reads it, and the next look around brings it over.
    h.later(60 * MINUTE);
    d.account.look().await;
    d.at.keep_up().await;
    assert_eq!((h.plex.liked().len(), h.plex.lists.lock().len()), (1, 1));
    assert_eq!(d.at.0.d.shared.get::<bool>(BROUGHT_KEY), Some(true));
}

#[tokio::test]
async fn a_late_first_read_doesnt_do_again_what_another_device_did() {
    for bridge in [false, true] {
        let h = home().await;
        let late = h.device(bridge);
        late.signs_in("one", START);
        late.db.write(|c| Ok(c.execute("DELETE FROM import_bring_sources", [])?)).unwrap();
        // Neither read here nor handed over yet.
        *late.post.link.lock() = Link::Down;
        late.at.signed_in().await.unwrap();
        assert!(late.db.read(|c| kv_get(c, COMES_KEY)).unwrap().is_some());
        // Another of the user's devices brought it over, and the likes were
        // taken off since.
        late.at.0.d.shared.put(BROUGHT_KEY, &true).unwrap();
        *late.post.link.lock() = Link::Fine;
        h.later(60 * MINUTE);
        late.account.look().await;
        late.at.keep_up().await;
        late.bring.pass().await;
        h.round().await;
        assert_eq!(h.host.holding(), bridge);
        assert!(h.plex.liked().is_empty() && h.plex.lists.lock().is_empty(), "bridge: {bridge}");
        assert_eq!(late.db.read(|c| kv_get(c, COMES_KEY)).unwrap(), None);
    }
}

#[tokio::test]
async fn signing_in_again_forgets_the_sign_in_before() {
    let h = home().await;
    let d = h.device(false);
    d.signs_in("one", START);
    d.db.write(|c| Ok(c.execute("DELETE FROM import_bring_sources", [])?)).unwrap();
    d.at.signed_in().await.unwrap();
    d.at.0.d.shared.put(BROUGHT_KEY, &true).unwrap();
    d.at.signed_in().await.unwrap();
    assert_eq!(d.db.read(|c| kv_get(c, COMES_KEY)).unwrap(), None);
}

#[tokio::test]
async fn signing_in_leaves_what_a_download_sent_alone() {
    let h = home().await;
    let d = h.device(false);
    d.signs_in("one", START);
    d.at.read().await.unwrap();
    d.db.write(|c| {
        c.execute("DELETE FROM import_bring_sources", [])?;
        crate::import::bring::mark_brought(c, "streaming", START)?;
        crate::import::bring::record(c, "pl:streaming:evening", Some(("Evening", "gone1")), &["t1".into()], &["t1".into()])?;
        crate::import::bring::mark_gone(c, "pl:streaming:evening")
    })
    .unwrap();
    let of = |t: &str| d.db.read(|c| Ok(c.query_row("SELECT count(*) FROM import_bring_lists WHERE target = ?1 AND gone = 1", [t], |r| r.get::<_, i64>(0))?)).unwrap();
    // Signed in, not read since: the deleted playlist is still known as such.
    h.later(MINUTE);
    d.at.signed_in().await.unwrap();
    d.at.keep_up().await;
    assert_eq!(of("pl:streaming:evening"), 1);
    // Then it's the account's, and stays deleted.
    d.at.read_here().await;
    assert_eq!(of("pl:streaming-account:evening"), 1);
    assert!(h.plex.lists.lock().is_empty());
}

#[tokio::test]
async fn a_bridge_left_out_by_another_server_keeps_the_handover_open() {
    let h = home().await;
    let d = h.device(true);
    *d.post.link.lock() = Link::NoAnswer;
    d.signs_in("one", START);
    d.at.hand_over().await.unwrap();
    d.post.hidden.store(true, Ordering::SeqCst);
    h.later(GOOD_FOR_MS + 5 * MINUTE);
    d.at.keep_up().await;
    d.account.read().await;
    assert!(h.service.received_requests().await.unwrap().is_empty(), "the Bridge has it");
}

#[tokio::test]
async fn what_a_data_download_sent_isnt_sent_again() {
    let h = home().await;
    let d = h.device(true);
    d.signs_in("one", START);
    // The download liked Dawn and made Evening; both undone in Platter since.
    d.db.write(|c| {
        crate::import::bring::mark_brought(c, "streaming", START)?;
        crate::import::bring::record(c, "liked:streaming", None, &["t1".into()], &["t1".into()])?;
        crate::import::bring::record(c, "pl:streaming:evening", Some(("Evening", "gone1")), &["t1".into()], &["t1".into()])?;
        crate::import::bring::mark_gone(c, "pl:streaming:evening")
    })
    .unwrap();
    d.at.hand_over().await.unwrap();
    h.round().await;
    assert!(h.plex.liked().is_empty(), "{:?}", h.plex.liked());
    assert!(h.plex.lists.lock().is_empty());
}

#[tokio::test]
async fn with_arrivals_off_what_was_here_all_along_still_goes() {
    let h = home().await;
    let d = h.device(true);
    let mut s = crate::settings::load(&d.db);
    (s.bring_like_arrivals, s.bring_fill_playlists) = (false, false);
    crate::settings::save(&d.db, &s).unwrap();
    d.signs_in("one", START);
    d.at.hand_over().await.unwrap();
    h.later(5 * MINUTE);
    h.round().await;
    assert_eq!((h.plex.liked().len(), h.plex.lists.lock().len()), (1, 1));
}

#[tokio::test]
async fn a_page_seen_while_reading_moves_on_when_the_read_is_done() {
    let h = home().await;
    let d = h.device(true);
    d.signs_in("one", START);
    d.at.hand_over().await.unwrap();
    d.at.account_status().await;
    let mut p: Value = d.db.read(|c| Ok(serde_json::from_str(&kv_get(c, "import.device.page")?.unwrap()).unwrap())).unwrap();
    p["view"]["account"]["state"] = json!("reading");
    d.db.write(|c| kv_set(c, "import.device.page", &p.to_string())).unwrap();
    h.later(MINUTE);
    h.round().await;
    *d.post.link.lock() = Link::Down;
    d.post.status(h.now());
    assert_eq!(d.state().await, "connected");
}

#[tokio::test]
async fn getting_albums_runs_lidarrs_check_first() {
    let h = home().await;
    assert!(h.r.lidarr.last_check().is_none());
    let d = h.device(true);
    d.signs_in("one", START);
    d.at.hand_over().await.unwrap();
    h.round().await;
    assert!(h.r.lidarr.last_check().is_some());
    assert_eq!(d.at.bring_status().await.unwrap()["lidarr"]["ready"], true);
}

#[tokio::test]
async fn while_the_bridge_has_it_the_account_counts_only_there() {
    let h = home().await;
    let d = h.device(false);
    d.signs_in("one", START);
    d.at.read().await.unwrap();
    d.bring.adopt(SOURCE).await.unwrap();
    let count = |x: &Device| x.db.read(|c| Ok(crate::import::bring::summary(c)?.liked.total)).unwrap();
    assert_eq!(count(&d), 2);
    d.db.write(|c| kv_set(c, AWAY_KEY, "1")).unwrap();
    assert_eq!(count(&d), 0);
    assert!(d.db.read(crate::import::bring::brought).unwrap().is_empty());
}

#[tokio::test]
async fn a_lost_answer_is_settled_by_the_bridge_and_not_by_time() {
    let h = home().await;
    let d = h.device(true);
    *d.post.link.lock() = Link::NoAnswer;
    d.signs_in("one", START);
    d.at.hand_over().await.unwrap();
    // A second try that never leaves says nothing about the first.
    *d.post.link.lock() = Link::Down;
    h.later(4 * MINUTE);
    assert!(!d.at.hand_over().await.unwrap());
    // The computer slept past the end of it, and looks before the Bridge
    // was heard from.
    h.later(60 * MINUTE);
    d.at.keep_up().await;
    d.account.read().await;
    assert!(h.service.received_requests().await.unwrap().is_empty(), "the Bridge has it");
    d.post.status(h.now());
    d.at.keep_up().await;
    assert_eq!((d.token(), h.held().as_deref()), (None, Some("one")));
}

#[tokio::test]
async fn a_bridge_gone_for_good_in_a_handover_gives_the_sign_in_back() {
    let h = home().await;
    let d = h.device(true);
    *h.who.0.lock() = None;
    *d.post.link.lock() = Link::NoAnswer;
    d.signs_in("one", START);
    d.at.hand_over().await.unwrap();
    h.later(device::SILENT_MS + GOOD_FOR_MS + 2 * MINUTE);
    d.at.keep_up().await;
    d.account.read().await;
    assert_eq!(d.state().await, "connected");
}

/// A device with a data download brought over that liked Dawn, and the
/// account held by the Bridge.
async fn a_phone_with_a_download(h: &Home) -> Device {
    let d = h.device(true);
    d.signs_in("one", START);
    d.at.hand_over().await.unwrap();
    h.round().await;
    h.host.answer(Request::Adopt).await.unwrap();
    let phone = h.device(true);
    phone
        .db
        .write(|c| {
            crate::import::bring::mark_brought(c, "streaming", START)?;
            c.execute("INSERT INTO import_sources (source, imported_at, file_name, stats) VALUES ('streaming', ?1, 'a.zip', '{}')", [START])?;
            Ok(())
        })
        .unwrap();
    phone.post.status(h.now());
    phone
}

#[tokio::test]
async fn the_servers_likes_stay_the_ones_that_count_look_after_look() {
    let h = home().await;
    let phone = a_phone_with_a_download(&h).await;
    let mark = || phone.db.read(|c| kv_get(c, "bring.accountLikes")).unwrap();
    // The first look asks what the server has, before anything is sent.
    phone.at.keep_up().await;
    assert_eq!(mark().as_deref(), Some("1"));
    for _ in 0..3 {
        h.later(5 * MINUTE);
        phone.at.keep_up().await;
        assert_eq!(mark().as_deref(), Some("1"));
    }
}

#[tokio::test]
async fn not_knowing_whose_server_it_is_changes_nothing() {
    let h = home().await;
    let phone = a_phone_with_a_download(&h).await;
    phone.at.keep_up().await;
    let away = || phone.db.read(|c| kv_get(c, AWAY_KEY)).unwrap().is_some();
    assert!(away());
    phone.post.known.store(false, Ordering::SeqCst);
    phone.at.keep_up().await;
    assert!(away(), "just after the start, or offline");
    assert!(phone.at.sign_out().await.is_err(), "it can't be said to have worked");
    assert!(h.host.holding());
    phone.post.known.store(true, Ordering::SeqCst);
    phone.at.sign_out().await.unwrap();
    phone.at.keep_up().await;
    assert!(!away());
}

#[tokio::test]
async fn another_users_server_doesnt_make_the_download_count_again() {
    let h = home().await;
    let phone = a_phone_with_a_download(&h).await;
    phone.at.keep_up().await;
    let away = || phone.db.read(|c| kv_get(c, AWAY_KEY)).unwrap().is_some();
    assert!(away());
    // On a friend's server the Bridge is out of sight, not gone.
    phone.post.hidden.store(true, Ordering::SeqCst);
    phone.at.keep_up().await;
    assert!(away());
    phone.post.hidden.store(false, Ordering::SeqCst);
    phone.at.keep_up().await;
    assert!(away());
}

#[tokio::test]
async fn a_sign_in_made_while_the_bridge_answers_stays() {
    let h = home().await;
    let d = h.device(true);
    *d.post.link.lock() = Link::NoAnswer;
    d.signs_in("one", START);
    d.at.hand_over().await.unwrap();
    // The answer to the first comes when a second sign-in is kept.
    *d.post.link.lock() = Link::Fine;
    d.signs_in("two", START + MINUTE);
    d.post.status(h.now());
    d.at.keep_up().await;
    assert_eq!((d.token(), h.held().as_deref()), (None, Some("two")));
}

#[tokio::test]
async fn signing_in_while_the_bridge_answers_doesnt_spin() {
    let h = home().await;
    let d = h.device(true);
    *d.post.link.lock() = Link::NoAnswer;
    d.signs_in("one", START);
    d.at.hand_over().await.unwrap();
    d.post.status(h.now());
    // The browser is open for another sign-in.
    let a = d.account.clone();
    let signing = tokio::spawn(async move { a.sign_in().await });
    while !matches!(d.account.status().state, crate::import::account::State::SigningIn) {
        tokio::task::yield_now().await;
    }
    d.at.keep_up().await;
    // Nothing asks for another pass at once.
    let again = tokio::time::timeout(std::time::Duration::from_millis(100), d.at.0.wake.notified()).await;
    assert!(again.is_err());
    d.account.cancel();
    let _ = signing.await;
    d.at.keep_up().await;
    assert_eq!((d.token(), h.held().as_deref()), (None, Some("one")));
}

#[tokio::test]
async fn the_first_read_is_told_at_once() {
    let h = home().await;
    let d = h.device(true);
    d.signs_in("one", START);
    d.at.hand_over().await.unwrap();
    h.host.news().await;
    h.round().await;
    tokio::time::timeout(std::time::Duration::from_secs(1), h.host.news()).await.expect("a page waits for it");
    h.later(2 * 60 * MINUTE);
    h.round().await;
    assert!(tokio::time::timeout(std::time::Duration::from_millis(50), h.host.news()).await.is_err(), "later ones go with the next status");
}

#[tokio::test]
async fn album_picks_wait_for_the_first_read() {
    let h = home().await;
    let d = h.device(true);
    d.signs_in("one", START);
    d.db.write(|c| {
        c.execute("INSERT INTO import_bring_albums (key, artist, album, asked_at, state) VALUES ('k', 'Lark', 'Birds', 1, 'picking')", [])?;
        Ok(())
    })
    .unwrap();
    d.at.hand_over().await.unwrap();
    h.service.reset().await;
    h.round().await;
    let kept = |db: &DbHandle| db.read(|c| Ok(c.query_row("SELECT count(*) FROM import_bring_albums", [], |r| r.get::<_, i64>(0))?)).unwrap();
    assert_eq!(kept(&h.r.db), 1, "the account couldn't be read, so nothing says it isn't wanted");
}

#[tokio::test]
async fn the_newest_change_of_settings_is_the_one_followed() {
    let h = home().await;
    let d = h.device(true);
    d.signs_in("one", START);
    d.at.hand_over().await.unwrap();
    let remove = || crate::settings::load(&h.r.db).streaming_remove;
    let was = remove();
    let other = Prefs { remove: !was, ..Prefs::default() };
    // A computer that never changed them doesn't undo what's followed.
    h.host.set_prefs(&other, 0).unwrap();
    assert_eq!(remove(), was);
    h.host.set_prefs(&other, h.now() + MINUTE).unwrap();
    assert_eq!(remove(), !was);
    h.host.set_prefs(&Prefs::default(), h.now()).unwrap();
    assert_eq!(remove(), !was);

    // A device handing over doesn't undo a newer change either.
    d.signs_in("two", h.now());
    d.post.status(h.now());
    d.at.hand_over().await.unwrap();
    assert_eq!(remove(), !was);

    // Only a change moves the time.
    let mut s = Settings::default();
    let at = |s: &Settings, now: i64| d.db.write(|c| prefs_now(c, s, now)).unwrap().1;
    assert_eq!((at(&s, 5), at(&s, 6)), (0, 0));
    s.streaming_remove = !s.streaming_remove;
    assert_eq!((at(&s, 7), at(&s, 8)), (7, 7));
}

#[test]
fn the_settings_a_device_sends_come_out_the_same() {
    let p = Prefs { remove: true, playlists: false, per_day: 7, ..Default::default() };
    let mut s = Settings::default();
    p.put(&mut s);
    assert_eq!(Prefs::of(&s), p);
    // An ask from a newer build is answered with a no, not dropped.
    assert_eq!(serde_json::from_value::<Request>(json!({ "k": "dance", "x": 1 })).unwrap(), Request::Unknown);
}
