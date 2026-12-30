//! Platter Bridge: the pair code, sealed frames, pairing, and a desktop and
//! a Bridge talking through an in-process ntfy (never the real ntfy.sh).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::json;

use super::code::PairCode;
use super::desktop::{Desktop, DesktopDeps};
use super::link::{self, Counter, Guard, Link, Reassembler, Side};
use super::pair::{Joining, Offer};
use super::run::{Bridge, Env, FromEnv, Parts};
use super::wire::{MusicAccess, Msg};
use crate::db::DbHandle;
use crate::error::AppResult;
use crate::lidarr::check::PlexFiles;
use crate::lidarr::{ArtistMbid, Lidarr, LidarrDeps, PlexMusic};
use crate::plex::keychain::{ACCOUNT_TOKEN, MemoryStore, TokenStore};
use crate::plex::token::Token;
use crate::social::listen::fake_ntfy::FakeNtfy;
use crate::social::listen::relay::{Ntfy, RelayFactory};
use crate::social::listen::seal::Rejected;
use crate::sync::SyncStore;
use crate::sync::store::LIDARR;
use crate::web::Web;
use crate::web::fake::FakeWeb;

const NOW: u64 = 1_800_000_000_000;
const LIDARR_URL: &str = "http://10.20.30.40:8686";
const LIDARR_KEY: &str = "abc123lidarrkey";
const PLEX_TOKEN: &str = "plextoken-SECRET";

// ---------------------------------------------------------------- the code

#[test]
fn a_pair_code_round_trips_and_says_nothing() {
    let c = PairCode::new(None, 1_700_000_000);
    let t = c.text();
    assert!(t.starts_with("PB1-") && t.len() < 70, "{t}");
    assert_eq!(PairCode::parse(&t), Some(c.clone()));
    // Copied with a line break in it.
    let (a, b) = t.split_at(20);
    assert_eq!(PairCode::parse(&format!("{a}\n {b}")), Some(c.clone()));
    let own = PairCode::new(Some("https://ntfy.example.org".into()), 1_700_000_000);
    assert_eq!(PairCode::parse(&own.text()).unwrap().relay.as_deref(), Some("https://ntfy.example.org"));
    for bad in ["", "PB1-", "PB2-abc", "platter://join/abc", &t[..30]] {
        assert!(PairCode::parse(bad).is_none(), "{bad}");
    }
    assert!(c.expired(1_700_000_000 + i64::from(super::code::VALID_S) + 1));
    assert_eq!(format!("{c:?}"), "PairCode(..)");
}

// ---------------------------------------------------------------- frames

fn pair_links() -> (Link, Link) {
    let secret = [7u8; 32];
    let d = Link { id: "l1".into(), secret, relay: "http://relay".into(), side: Side::Desktop, me: "desk".into(), peer: "brdg".into() };
    let b = Link { id: "l1".into(), secret, relay: "http://relay".into(), side: Side::Bridge, me: "brdg".into(), peer: "desk".into() };
    (d, b)
}

#[test]
fn a_big_message_is_split_sealed_and_put_back_together() {
    let (d, b) = pair_links();
    assert_eq!(d.outbox(), b.inbox());
    assert_ne!(d.outbox().topic, d.inbox().topic);
    // Enough that even deflated it needs several pieces.
    let body: String = (0..40_000u32).map(|_| char::from(b'a' + rand::random::<u8>() % 26)).collect();
    let msg = Msg::Answer { id: 3, status: 200, body: body.clone() };
    let mut c = Counter::default();
    let bodies = link::seal_msg(&d.outbox(), &d.me, &mut c, &msg, NOW).unwrap();
    assert!(bodies.len() > 3, "{}", bodies.len());
    assert!(bodies.iter().all(|x| x.starts_with("1.") && x.len() < 4096));
    let mut g = Guard::default();
    let mut r = Reassembler::default();
    let mut out = None;
    for x in &bodies {
        let f = link::open_frame(&b.inbox(), x, NOW).unwrap();
        g.accept(&f).unwrap();
        out = r.add(f, NOW).or(out);
    }
    match out {
        Some(Msg::Answer { id: 3, status: 200, body: got }) => assert_eq!(got, body),
        _ => panic!("not put back together"),
    }
}

#[test]
fn frames_from_elsewhere_late_or_twice_are_dropped() {
    let (d, b) = pair_links();
    let mut c = Counter::default();
    let x = link::seal_msg(&d.outbox(), &d.me, &mut c, &Msg::Unpair, NOW).unwrap().remove(0);
    // Another link's key, or the other direction.
    let other = Link { secret: [8u8; 32], ..b.clone() };
    assert_eq!(link::open_frame(&other.inbox(), &x, NOW).unwrap_err(), Rejected::BadSeal);
    assert!(link::open_frame(&d.inbox(), &x, NOW).is_err());
    // A changed byte.
    let mut t = x.clone().into_bytes();
    t[10] = if t[10] == b'A' { b'B' } else { b'A' };
    assert!(link::open_frame(&b.inbox(), std::str::from_utf8(&t).unwrap(), NOW).is_err());
    // Too late.
    assert_eq!(link::open_frame(&b.inbox(), &x, NOW + link::TTL_MS + 1).unwrap_err(), Rejected::Expired);
    // Twice.
    let mut g = Guard::default();
    let f = link::open_frame(&b.inbox(), &x, NOW).unwrap();
    g.accept(&f).unwrap();
    assert_eq!(g.accept(&f).unwrap_err(), Rejected::Replayed);
    // Counters keep going up across a restart (they start at the clock).
    let mut c2 = Counter::starting_at(c.last());
    assert!(c2.next(NOW) > c.last());
    assert!(Counter::default().next(NOW + 1) > c.last());
}

#[test]
fn a_frame_opened_twice_at_once_is_taken_once() {
    let dir = tempfile::tempdir().unwrap();
    let db = DbHandle::open(dir.path().join("l.db")).unwrap();
    let links = super::links::Links::new(db, Arc::new(MemoryStore::new()));
    let (d, b) = pair_links();
    links.add(&b, "Desk", "1", 1).unwrap();
    let mut c = Counter::default();
    let x = link::seal_msg(&d.outbox(), &d.me, &mut c, &Msg::Unpair, NOW).unwrap().remove(0);
    let f = link::open_frame(&b.inbox(), &x, NOW).unwrap();
    // Many at once: only one gets past the guard.
    let taken: usize = std::thread::scope(|s| {
        let hs: Vec<_> = (0..8).map(|_| s.spawn(|| links.accept("l1", &[&f]) as usize)).collect();
        hs.into_iter().map(|h| h.join().unwrap()).sum()
    });
    assert_eq!(taken, 1);
    assert!(!links.accept("l1", &[&f]), "and never again");
    assert!(!links.accept("gone", &[&f]), "a link that isn't there takes nothing");
}

// ---------------------------------------------------------------- pairing

#[test]
fn a_code_pairs_one_bridge_once() {
    let code = PairCode::new(Some("http://relay".into()), (NOW / 1000) as i64);
    let mut offer = Offer::new(code.clone(), "Desk");
    let (j, (topic, join)) = Joining::start(code.clone(), "Shed", "1.0", NOW).unwrap();
    assert_eq!(topic, offer.listen_topic());
    let ((wtopic, welcome), paired) = offer.answer(&join, NOW).unwrap();
    assert_eq!(wtopic, j.listen_topic());
    assert_eq!(paired.name, "Shed");
    assert!(j.is_welcome(&welcome, NOW));
    let desk = j.finish(&welcome, NOW).unwrap();
    assert_eq!(desk.name, "Desk");
    assert_eq!(desk.link.id, paired.link.id);
    assert_eq!(desk.link.secret, paired.link.secret);
    assert_eq!((desk.link.side, paired.link.side), (Side::Bridge, Side::Desktop));
    // Anyone else with the code later gets nothing.
    let (_, (_, again)) = Joining::start(code.clone(), "Other", "1.0", NOW).unwrap();
    assert!(offer.answer(&again, NOW).is_none(), "the code is good once");
    // A join for another code doesn't open.
    let other = PairCode::new(None, (NOW / 1000) as i64);
    let mut o2 = Offer::new(other, "Desk");
    let (_, (_, wrong)) = Joining::start(code, "Shed", "1.0", NOW).unwrap();
    assert!(o2.answer(&wrong, NOW).is_none());
}

#[test]
fn an_expired_code_does_nothing() {
    let code = PairCode::new(None, 1_000);
    assert!(Joining::start(code, "Shed", "1.0", 1_000 * 1000 + 2 * 3_600_000).is_err());
}

// ---------------------------------------------------------------- end to end

struct NoPlex;

#[async_trait]
impl PlexMusic for NoPlex {
    async fn music_files(&self) -> AppResult<PlexFiles> {
        Ok(PlexFiles::default())
    }
}

struct NoMbid;

#[async_trait]
impl ArtistMbid for NoMbid {
    async fn artist_mbid(&self, _: &str, _: &str) -> Option<String> {
        None
    }
}

struct NoMb;

#[async_trait]
impl crate::lidarr::mbpick::MbGet for NoMb {
    async fn get(&self, _: &str) -> AppResult<Option<serde_json::Value>> {
        Ok(None)
    }
}

struct End {
    db: DbHandle,
    keys: Arc<MemoryStore>,
    store: SyncStore,
    lidarr: Lidarr,
    web: Arc<FakeWeb>,
}

fn side(dir: &std::path::Path, name: &str) -> End {
    let db = DbHandle::open(dir.join(format!("{name}.db"))).unwrap();
    let keys = Arc::new(MemoryStore::new());
    let store = SyncStore::new(db.clone(), name);
    let web = Arc::new(FakeWeb::new());
    let label = name.to_string();
    let lidarr = Lidarr::new(LidarrDeps {
        web: web.clone() as Arc<dyn Web>,
        keys: keys.clone(),
        db: db.clone(),
        plex: Arc::new(NoPlex),
        clock: Arc::new(crate::db::queries::now_s),
        mb: Arc::new(NoMb),
        artist_mbid: Arc::new(NoMbid),
        album_wait: Duration::ZERO,
        shared: crate::lidarr::shared::Shared::new(store.clone(), Arc::new(move || label.clone())),
        plex_server: Arc::new(crate::lidarr::plexside::fake::FakePlex::default()),
    });
    End { db, keys, store, lidarr, web }
}

pub(super) async fn until(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..200 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_desktop_and_a_bridge_pair_and_talk_only_in_sealed_messages() {
    let ntfy = FakeNtfy::start().await;
    let tmp = tempfile::tempdir().unwrap();
    let relays: Arc<dyn RelayFactory> = Arc::new(Ntfy::new().unwrap());

    // The desktop: Lidarr and Plex set up.
    let d = side(tmp.path(), "desk");
    let mut s = crate::settings::load(&d.db);
    s.lidarr_url = LIDARR_URL.into();
    s.lidarr_staging_folder = "/data/staging/music".into();
    crate::settings::save(&d.db, &s).unwrap();
    d.lidarr.set_key(Some(LIDARR_KEY)).unwrap();
    d.keys.set(ACCOUNT_TOKEN, &Token::new(PLEX_TOKEN).unwrap()).unwrap();
    let desk = Desktop::new(DesktopDeps {
        db: d.db.clone(),
        keys: d.keys.clone(),
        relays: relays.clone(),
        clock: Arc::new(super::peer::system_ms),
        store: d.store.clone(),
        lidarr: d.lidarr.clone(),
        plex: None,
        name: Arc::new(|| "Desk".to_string()),
    });
    tokio::spawn(desk.clone().run());
    let start = desk.pair_start(Some(ntfy.url.clone())).unwrap();
    assert_eq!(desk.overview().pairing.as_ref().map(|p| p.code.as_str()), Some(start.code.as_str()));

    // The Bridge, started with the code.
    let b = side(tmp.path(), "bridge");
    b.web.route("/api/v1/system/status", None, 200, r#"{"appName": "Lidarr", "version": "2.8.2"}"#);
    let env = Env { data: tmp.path().join("bridge-data"), name: "Shed Bridge".into(), pair_code: Some(start.code.clone()), ..Default::default() };
    let bridge = Bridge::new(Parts {
        env,
        db: b.db.clone(),
        keys: b.keys.clone(),
        relays: relays.clone(),
        clock: Arc::new(super::peer::system_ms),
        store: b.store.clone(),
        lidarr: b.lidarr.clone(),
        web: b.web.clone(),
        plex: None,
        music: MusicAccess::ReadOnly,
    });
    assert_eq!(tokio::time::timeout(Duration::from_secs(20), bridge.pair_from_env()).await.unwrap().unwrap(), FromEnv::Paired);
    let (stop_tx, stop) = tokio::sync::watch::channel(false);
    tokio::spawn(bridge.clone().run(stop));

    // The desktop hears the Bridge and sends how to reach Lidarr, sealed.
    until("the Bridge's settings", || crate::settings::load(&b.db).lidarr_url == LIDARR_URL).await;
    until("the Lidarr key on the Bridge", || b.lidarr.status().has_key).await;
    assert!(b.keys.get(ACCOUNT_TOKEN).unwrap().is_none(), "the Plex account's sign-in never reaches the Bridge");
    assert_eq!(crate::settings::load(&b.db).lidarr_staging_folder, "/data/staging/music");
    until("the Bridge in Settings", || desk.overview().bridges.first().is_some_and(|x| x.name == "Shed Bridge" && x.online)).await;
    let ov = desk.overview();
    assert!(ov.pairing.is_none(), "the code is used up");
    assert_eq!(ov.bridges[0].music, MusicAccess::ReadOnly);
    // The Bridge already used this code: starting again with it is skipped,
    // and only the code's fingerprint was kept.
    assert_eq!(bridge.pair_from_env().await.unwrap(), FromEnv::UsedUp);
    let kept: Vec<String> = b.db.read(|c| {
        let mut st = c.prepare("SELECT value FROM kv")?;
        let rows = st.query_map([], |r| r.get::<_, String>(0))?;
        Ok(rows.filter_map(Result::ok).collect())
    }).unwrap();
    assert!(kept.iter().any(|v| v.contains(&PairCode::parse(&start.code).unwrap().fingerprint())));
    assert!(kept.iter().all(|v| !v.contains(&start.code[4..])), "the code itself isn't kept");

    // The home Platter route: the desktop reads Lidarr through the Bridge.
    let route = desk.route().expect("a route through the Bridge");
    let r = crate::lidarr::api::LidarrGet::get(route.as_ref(), "/system/status", &[]).await.unwrap();
    assert_eq!(r.status, 200);
    assert!(String::from_utf8_lossy(&r.body).contains("Lidarr"));
    let asked = b.web.log.lock().iter().map(|r| r.url.clone()).collect::<Vec<_>>();
    assert!(asked.iter().any(|u| u == &format!("{LIDARR_URL}/api/v1/system/status")), "{asked:?}");
    // Odd paths are refused on the Bridge.
    assert!(crate::lidarr::api::LidarrGet::get(route.as_ref(), "/../../etc", &[]).await.is_err());

    // Shared Lidarr state goes both ways.
    let ds = crate::lidarr::shared::Shared::new(d.store.clone(), Arc::new(|| "Desk".into()));
    ds.put("artist:k1", &json!({"mode": "protected", "name": "Quiet Hours"})).unwrap();
    until("the desktop's entry on the Bridge", || b.store.has_entry(&LIDARR, "artist:k1").unwrap_or(false)).await;
    let bs = crate::lidarr::shared::Shared::new(b.store.clone(), Arc::new(|| "Shed Bridge".into()));
    bs.put("cursor:x", &json!({"lastId": 4, "lastDate": "", "device": "Shed Bridge", "at": 1})).unwrap();
    until("the Bridge's entry on the desktop", || d.store.has_entry(&LIDARR, "cursor:x").unwrap_or(false)).await;

    // Everything on the relay was sealed: no address, key, token, name or key name.
    let all = ntfy.published();
    assert!(all.len() > 4);
    for m in &all {
        assert!(m.body.starts_with("1."), "{}", m.body);
        assert!(m.topic.len() == 40 && m.topic.bytes().all(|c| c.is_ascii_hexdigit()), "{}", m.topic);
        for secret in ["10.20.30.40", LIDARR_KEY, PLEX_TOKEN, "Shed Bridge", "Desk", "artist:k1", "Quiet Hours", &start.code[4..]] {
            assert!(!m.body.contains(secret) && !m.topic.contains(secret), "{secret} travelled in the clear");
        }
    }

    // Unpairing reaches the Bridge.
    let id = desk.overview().bridges[0].id.clone();
    desk.unpair(&id).await.unwrap();
    assert!(desk.overview().bridges.is_empty());
    until("the Bridge to forget the desktop", || bridge.wire.links.all().is_empty()).await;
    let _ = stop_tx.send(true);
}

#[tokio::test]
async fn the_bridge_passes_on_only_lidarr_reads_and_platters_fixed_writes() {
    let web = Arc::new(FakeWeb::new());
    web.route("/api/v1/", None, 200, "{}");
    let home = crate::lidarr::api::DirectRoute::new(web.clone(), LIDARR_URL, Token::new(LIDARR_KEY).unwrap(), vec![], crate::lidarr::api::Route::Home).unwrap();
    web.route("/api/v1/notification", None, 200, r#"[{"id": 1, "name": "Plex", "fields": [{"name": "authToken", "value": "plex-secret"}]}]"#);
    let ask = |m: Msg| {
        let home = &home;
        async move { super::route::serve(Some(home), "/data/staging/music", &m).await }
    };
    let get = |p: &str| Msg::Get { id: 1, path: p.into(), query: vec![] };
    let write = |m: &str, p: &str, b: &str| Msg::Write { id: 2, method: m.into(), path: p.into(), body: b.into() };
    assert!(matches!(ask(get("/artist")).await, Some(Msg::Answer { status: 200, .. })));
    for p in ["/../config", "artist", "/artist?x=1", "//evil", "/config/host", "/system/backup", "/log/file", "/indexer", "/downloadclient", "/indexer/1", "/downloadclient/2", "/filesystem"] {
        assert!(matches!(ask(get(p)).await, Some(Msg::Failed { .. })), "{p}");
    }
    // Keys never travel back.
    let Some(Msg::Answer { body, .. }) = ask(get("/notification")).await else { panic!("no answer") };
    assert!(!String::from_utf8_lossy(&super::route::response(200, &body).body).contains("plex-secret"));
    assert!(matches!(ask(write("PUT", "/album/monitor", r#"{"albumIds": [1], "monitored": false, "extra": 1}"#)).await, Some(Msg::Answer { .. })));
    assert!(matches!(ask(write("DELETE", "/artist/3", "")).await, Some(Msg::Failed { .. })));
    assert!(matches!(ask(write("POST", "/command", r#"{"name": "RescanFolders"}"#)).await, Some(Msg::Failed { .. })));
    assert!(matches!(ask(write("POST", "/rootfolder", r#"{"path": "/", "defaultQualityProfileId": 1, "defaultMetadataProfileId": 1}"#)).await, Some(Msg::Failed { .. })));
    let sent: Vec<String> = web.log.lock().iter().map(|r| r.url.clone()).collect();
    assert_eq!(sent, [format!("{LIDARR_URL}/api/v1/artist"), format!("{LIDARR_URL}/api/v1/notification"), format!("{LIDARR_URL}/api/v1/album/monitor")]);
    assert_eq!(web.bodies("/album/monitor"), [r#"{"albumIds":[1],"monitored":false}"#], "rebuilt from only what Platter sends");
    assert!(super::route::serve(None, "", &get("/artist")).await.is_some_and(|m| matches!(m, Msg::Failed { .. })));
    assert!(super::route::serve(Some(&home), "", &Msg::Unpair).await.is_none());
    // Folder listings only inside Lidarr's folders, named once.
    let fs = |q: Vec<(&str, &str)>| Msg::Get { id: 1, path: "/filesystem".into(), query: q.into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() };
    for q in [vec![("path", "/")], vec![("path", "/config")], vec![("path", "/data/staging/music/../../../config")], vec![("path", "/data/staging/music/A"), ("path", "/config")]] {
        assert!(matches!(ask(fs(q.clone())).await, Some(Msg::Failed { .. })), "{q:?}");
    }
    assert!(matches!(ask(fs(vec![("path", "/data/staging/music/A")])).await, Some(Msg::Answer { .. })));
}

#[test]
fn an_older_bridges_hello_means_no_waves() {
    let old: Msg = serde_json::from_value(json!({"t": "hello", "name": "Shed", "version": "0.2.20", "music": "none"})).unwrap();
    assert!(matches!(old, Msg::Hello { waves: false, radar: false, asks: false, .. }));
}

struct Quiet;

impl crate::social::Notifier for Quiet {
    fn notify(&self, _: &str, _: &str) {}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bring_in_my_listening_goes_to_the_bridge_sealed_and_comes_back() {
    use crate::db::listens::{ImportSource, ImportedPlay, insert_imported};
    use crate::lidarr::waves::{Waves, WavesDeps};
    let ntfy = FakeNtfy::start().await;
    let tmp = tempfile::tempdir().unwrap();
    let relays: Arc<dyn RelayFactory> = Arc::new(Ntfy::new().unwrap());
    let d = side(tmp.path(), "desk");
    let mut s = crate::settings::load(&d.db);
    s.lidarr_url = LIDARR_URL.into();
    s.bring_in = true;
    crate::settings::save(&d.db, &s).unwrap();
    d.lidarr.set_key(Some(LIDARR_KEY)).unwrap();
    // Listening history: one album played a lot.
    let plays: Vec<ImportedPlay> = (0..120)
        .map(|n| ImportedPlay {
            source: ImportSource::File,
            source_id: format!("streaming:{n}"),
            played_at: 1_700_000_000_000 + n * 1000,
            ms_played: Some(200_000),
            title: "Breathe In".into(),
            artist: Some("Northlight".into()),
            album: Some("Second Wind".into()),
            rating_key: None,
        })
        .collect();
    d.db.write(|c| insert_imported(c, &plays, 1)).unwrap();
    let waves = Waves::new(WavesDeps {
        lidarr: d.lidarr.clone(),
        notifier: Arc::new(Quiet),
        day_of: Arc::new(|at| at / 86_400),
        hidden: Arc::new(Vec::new),
        utc_offset: None,
    });
    let desk = Desktop::new(DesktopDeps {
        db: d.db.clone(),
        keys: d.keys.clone(),
        relays: relays.clone(),
        clock: Arc::new(super::peer::system_ms),
        store: d.store.clone(),
        lidarr: d.lidarr.clone(),
        plex: None,
        name: Arc::new(|| "Desk".to_string()),
    });
    desk.set_waves(waves.clone());
    tokio::spawn(desk.clone().run());
    let start = desk.pair_start(Some(ntfy.url.clone())).unwrap();

    let b = side(tmp.path(), "bridge");
    b.web.route("/api/v1/system/status", None, 200, r#"{"appName": "Lidarr", "version": "2.8.2"}"#);
    let env = Env { data: tmp.path().join("bridge-data"), name: "Shed Bridge".into(), pair_code: Some(start.code.clone()), ..Default::default() };
    let bridge = Bridge::new(Parts {
        env,
        db: b.db.clone(),
        keys: b.keys.clone(),
        relays: relays.clone(),
        clock: Arc::new(super::peer::system_ms),
        store: b.store.clone(),
        lidarr: b.lidarr.clone(),
        web: b.web.clone(),
        plex: None,
        music: MusicAccess::ReadOnly,
    });
    assert_eq!(tokio::time::timeout(Duration::from_secs(20), bridge.pair_from_env()).await.unwrap().unwrap(), FromEnv::Paired);
    let (stop_tx, stop) = tokio::sync::watch::channel(false);
    tokio::spawn(bridge.clone().run(stop));

    // The Bridge says it can run the waves; the desktop hands them over and
    // the Bridge's answer comes back.
    until("the plan on the Bridge", || bridge.waves.plan_running()).await;
    until("the Bridge's answer", || waves.lease().is_some_and(|l| l.acked && l.running)).await;
    assert_eq!(waves.status().unwrap().bridge.as_deref(), Some("Shed Bridge"));
    assert!(crate::settings::load(&b.db).bring_in);
    let on_bridge: i64 = b.db.read(|c| Ok(c.query_row("SELECT count(*) FROM imported_plays", [], |r| r.get(0))?)).unwrap();
    assert_eq!(on_bridge, 0, "no listening history on the Bridge");

    // Off on the desktop: the Bridge stops.
    let mut s = crate::settings::load(&d.db);
    s.bring_in = false;
    crate::settings::save(&d.db, &s).unwrap();
    waves.settings_changed();
    until("the Bridge to stop", || !bridge.waves.plan_running()).await;
    until("the waves back on the desktop", || waves.lease().is_none()).await;

    for m in &ntfy.published() {
        for secret in ["Second Wind", "Northlight", "Breathe In"] {
            assert!(!m.body.contains(secret), "{secret} travelled in the clear");
        }
    }
    let _ = stop_tx.send(true);
}

// ---------------------------------------------------------------- one-command install

const ENV_LIDARR: &str = "http://10.20.30.41:8686";
const ENV_KEY: &str = "envlidarrkey999";

fn bridge_from(b: &End, env: Env, relays: Arc<dyn RelayFactory>) -> Arc<Bridge> {
    Bridge::new(Parts {
        env,
        db: b.db.clone(),
        keys: b.keys.clone(),
        relays,
        clock: Arc::new(super::peer::system_ms),
        store: b.store.clone(),
        lidarr: b.lidarr.clone(),
        web: b.web.clone(),
        plex: None,
        music: MusicAccess::None,
    })
}

fn desktop_for(d: &End, name: &'static str, relays: Arc<dyn RelayFactory>) -> Arc<Desktop> {
    Desktop::new(DesktopDeps {
        db: d.db.clone(),
        keys: d.keys.clone(),
        relays,
        clock: Arc::new(super::peer::system_ms),
        store: d.store.clone(),
        lidarr: d.lidarr.clone(),
        plex: None,
        name: Arc::new(move || name.to_string()),
    })
}

#[tokio::test]
async fn the_bridge_starts_from_its_own_settings_with_no_computer_and_they_win() {
    let tmp = tempfile::tempdir().unwrap();
    let b = side(tmp.path(), "bridge");
    let env = Env {
        name: "Shed Bridge".into(),
        lidarr_url: Some(ENV_LIDARR.into()),
        lidarr_key: Some(ENV_KEY.into()),
        plex_url: Some("http://10.20.30.42:32400".into()),
        ..Default::default()
    };
    let bridge = bridge_from(&b, env, Arc::new(Ntfy::new().unwrap()));
    // Lidarr is set up before any computer said anything.
    assert_eq!(crate::settings::load(&b.db).lidarr_url, ENV_LIDARR);
    let st = b.lidarr.status();
    assert!(st.url_set && st.has_key);
    assert_eq!(b.keys.get(crate::lidarr::KEY_ACCOUNT).unwrap().unwrap().expose(), ENV_KEY);
    assert!(crate::keyhost::trusted(&b.db, crate::lidarr::KEY_ACCOUNT, ENV_LIDARR, &[ENV_LIDARR]), "the key goes only to its own address");
    assert_eq!(bridge.status().from_env, ["lidarrUrl", "lidarrKey", "plexUrl"]);
    // Not paired: it says how, and doesn't wait for a computer's Lidarr settings.
    assert!(bridge.catch_up_once().await.is_none());
    assert!(bridge.status().doing.contains("Add the Bridge"), "{}", bridge.status().doing);
    // A computer's settings come later: the Bridge's own win, the rest is taken.
    let cfg = super::wire::BridgeConfig {
        desktop: "Desk".into(),
        lidarr_url: LIDARR_URL.into(),
        lidarr_key: Some(LIDARR_KEY.into()),
        staging_folder: "/data/staging/music".into(),
        ..Default::default()
    };
    bridge.apply_config(&cfg).await.unwrap();
    let s = crate::settings::load(&b.db);
    assert_eq!(s.lidarr_url, ENV_LIDARR);
    assert_eq!(s.lidarr_staging_folder, "/data/staging/music");
    assert_eq!(b.keys.get(crate::lidarr::KEY_ACCOUNT).unwrap().unwrap().expose(), ENV_KEY);
}

#[test]
fn a_bridge_made_code_pairs_once_and_never_as_the_other_kind() {
    let code = PairCode::new(Some("http://relay".into()), (NOW / 1000) as i64);
    let text = code.bridge_text();
    assert!(text.starts_with("PBB-"), "{text}");
    assert_eq!(PairCode::parse_bridge_made(&text), Some(code.clone()));
    assert!(PairCode::parse(&text).is_none(), "a Bridge's code isn't a BRIDGE_PAIR_CODE");
    assert!(PairCode::parse_bridge_made(&code.text()).is_none());
    // The Bridge shows it; a phone enters it.
    let mut offer = Offer::from_bridge(code.clone(), "Shed Bridge");
    let (j, (topic, join)) = Joining::start_to_bridge(code.clone(), "Adam's phone", "1.0", NOW).unwrap();
    assert_eq!(topic, offer.listen_topic());
    let ((wtopic, welcome), phone) = offer.answer(&join, NOW).unwrap();
    assert_eq!(wtopic, j.listen_topic());
    assert_eq!(phone.name, "Adam's phone");
    let bridge = j.finish(&welcome, NOW).unwrap();
    assert_eq!(bridge.name, "Shed Bridge");
    assert_eq!(bridge.link.secret, phone.link.secret);
    assert_eq!((phone.link.side, bridge.link.side), (Side::Bridge, Side::Desktop), "each end keeps its own role");
    // Good once.
    let (_, (_, again)) = Joining::start_to_bridge(code.clone(), "Someone else", "1.0", NOW).unwrap();
    assert!(offer.answer(&again, NOW).is_none());
    // A join of the other kind with the same code doesn't open here, and the other way round.
    let mut offer2 = Offer::from_bridge(code.clone(), "Shed Bridge");
    let (_, (_, desk_kind)) = Joining::start(code.clone(), "Shed", "1.0", NOW).unwrap();
    assert!(offer2.answer(&desk_kind, NOW).is_none());
    let mut desk_offer = Offer::new(code.clone(), "Desk");
    let (_, (_, shown_kind)) = Joining::start_to_bridge(code, "Phone", "1.0", NOW).unwrap();
    assert!(desk_offer.answer(&shown_kind, NOW).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_phone_pairs_with_the_code_the_bridge_shows() {
    let ntfy = FakeNtfy::start().await;
    let tmp = tempfile::tempdir().unwrap();
    let relays: Arc<dyn RelayFactory> = Arc::new(Ntfy::new().unwrap());
    // The Bridge, started from its own settings, with no code given.
    let b = side(tmp.path(), "bridge");
    let env = Env {
        name: "Shed Bridge".into(),
        relay: Some(ntfy.url.clone()),
        lidarr_url: Some(ENV_LIDARR.into()),
        lidarr_key: Some(ENV_KEY.into()),
        ..Default::default()
    };
    let bridge = bridge_from(&b, env, relays.clone());
    let (stop_tx, stop) = tokio::sync::watch::channel(false);
    tokio::spawn(bridge.clone().run(stop));
    until("the Bridge's own code", || bridge.shown_code().is_some()).await;
    let code = bridge.shown_code().unwrap();
    let page = super::health::status_text(&bridge);
    assert!(page.contains(&code) && page.contains("Add the Bridge"), "{page}");

    // The phone: no Lidarr of its own.
    let p = side(tmp.path(), "phone");
    // The test relay runs on this computer: like anyone running their own
    // relay, the phone has it set, or a pasted code naming it is refused.
    let mut ps = crate::settings::load(&p.db);
    ps.listen_relay = ntfy.url.clone();
    crate::settings::save(&p.db, &ps).unwrap();
    let phone = desktop_for(&p, "Adam's phone", relays.clone());
    tokio::spawn(phone.clone().run());
    // The kind of code a computer makes is turned away at once, with words.
    let wrong = PairCode::new(None, (NOW / 1000) as i64).text();
    assert!(phone.join_bridge(&wrong).await.unwrap_err().to_string().contains("PBB-"));
    let name = tokio::time::timeout(Duration::from_secs(30), phone.join_bridge(&code)).await.unwrap().unwrap();
    assert_eq!(name, "Shed Bridge");
    until("the Bridge to stop showing the code", || bridge.shown_code().is_none()).await;
    assert_eq!(bridge.wire.links.all().len(), 1);
    // The Bridge says hello, so the phone hears it and its music access.
    until("the Bridge answering on the phone", || phone.overview().bridges.first().is_some_and(|x| x.online)).await;
    let ov = phone.overview();
    assert_eq!(ov.bridges[0].name, "Shed Bridge");
    // Its status says which settings are its own.
    until("the Bridge's status", || phone.overview().bridges[0].status.is_some()).await;
    assert_eq!(phone.overview().bridges[0].status.as_ref().unwrap().from_env, ["lidarrUrl", "lidarrKey"]);
    // Lidarr through the Bridge, which uses its own address and key.
    b.web.route("/api/v1/system/status", None, 200, r#"{"appName": "Lidarr", "version": "2.8.2"}"#);
    let route = phone.route().expect("a route through the Bridge");
    let r = crate::lidarr::api::LidarrGet::get(route.as_ref(), "/system/status", &[]).await.unwrap();
    assert_eq!(r.status, 200);
    assert!(b.web.log.lock().iter().any(|r| r.url == format!("{ENV_LIDARR}/api/v1/system/status")));
    // Nothing on the relay in the clear.
    for m in ntfy.published() {
        for secret in [ENV_KEY, ENV_LIDARR, "10.20.30.41", "Shed Bridge", "Adam's phone", &code[4..]] {
            assert!(!m.body.contains(secret) && !m.topic.contains(secret), "{secret} travelled in the clear");
        }
    }
    let _ = stop_tx.send(true);
}

#[tokio::test]
async fn the_bridge_never_keeps_the_plex_account_sign_in() {
    let tmp = tempfile::tempdir().unwrap();
    // A computer sends no account sign-in, whatever it's signed in with.
    let d = side(tmp.path(), "desk");
    d.keys.set(ACCOUNT_TOKEN, &Token::new(PLEX_TOKEN).unwrap()).unwrap();
    let desk = desktop_for(&d, "Desk", Arc::new(Ntfy::new().unwrap()));
    d.keys.set(crate::plex::keychain::SERVER_TOKEN, &Token::new(PLEX_TOKEN).unwrap()).unwrap();
    let cfg = desk.config().await;
    assert!(cfg.plex_token.is_none() && cfg.plex_server_token.is_none());
    assert_eq!(cfg.version, super::VERSION, "the config says which Platter sent it");
    let sent = serde_json::to_value(Msg::Config(Box::new(cfg.clone()))).unwrap();
    assert!(sent["plexToken"].is_null(), "no account sign-in, not even an empty one: {}", sent["plexToken"]);
    assert!(!sent.to_string().contains(PLEX_TOKEN));
    // Read back on a Bridge, it's still no sign-in.
    let back: Msg = serde_json::from_value(sent).unwrap();
    assert!(matches!(back, Msg::Config(c) if c.plex_token.is_none()));

    // An older computer's account sign-in is never kept; a server's own token is, in the keys file.
    let b = side(tmp.path(), "bridge");
    let bridge = bridge_from(&b, Env { name: "Shed".into(), ..Default::default() }, Arc::new(Ntfy::new().unwrap()));
    let old = super::wire::BridgeConfig { desktop: "Old desk".into(), plex_token: Some(PLEX_TOKEN.into()), plex_server: Some("m1".into()), ..Default::default() };
    bridge.apply_config(&old).await.unwrap();
    assert!(b.keys.get(ACCOUNT_TOKEN).unwrap().is_none());
    let shared = super::wire::BridgeConfig {
        plex_server: Some("m1".into()),
        plex_server_token: Some("server-only-token".into()),
        plex_connections: vec!["https://10-0-0-5.example.plex.direct:32400".into()],
        ..Default::default()
    };
    bridge.apply_config(&shared).await.unwrap();
    assert_eq!(b.keys.get(super::run::PLEX_SERVER_TOKEN).unwrap().unwrap().expose(), "server-only-token");
    assert!(b.keys.get(ACCOUNT_TOKEN).unwrap().is_none());
    let kv: Vec<String> = b.db.read(|c| {
        let mut st = c.prepare("SELECT value FROM kv")?;
        let rows = st.query_map([], |r| r.get::<_, String>(0))?;
        Ok(rows.filter_map(Result::ok).collect())
    }).unwrap();
    assert!(kv.iter().all(|v| !v.contains("server-only-token") && !v.contains(PLEX_TOKEN)), "no token in the database");

    // Only a token Plex gives a server that isn't the account's own counts as narrower.
    use crate::plex::discovery::{Connection, DiscoveredServer};
    let account = Token::new(PLEX_TOKEN).unwrap();
    let server = |id: &str, t: &str| DiscoveredServer {
        machine_id: id.into(),
        name: id.into(),
        owned: false,
        presence: true,
        version: None,
        connections: vec![Connection { uri: "https://10-0-0-5.example.plex.direct:32400".into(), kind: crate::plex::types::ConnectionKind::Local }],
        access_token: Some(Token::new(t).unwrap()),
    };
    let owned = [server("m1", PLEX_TOKEN)];
    assert!(super::run::server_only_token(&owned, &account, Some("m1")).is_none(), "an owned server's token is the account's");
    let both = [server("m1", PLEX_TOKEN), server("m2", "shared-token")];
    let (m, t, uris) = super::run::server_only_token(&both, &account, Some("m2")).unwrap();
    assert_eq!((m.as_str(), t.expose(), uris.len()), ("m2", "shared-token", 1));
    assert!(super::run::server_only_token(&both, &account, None).is_none(), "which server isn't a guess");
}

#[tokio::test]
async fn a_pair_code_left_in_the_container_is_skipped_once_used_or_expired() {
    let tmp = tempfile::tempdir().unwrap();
    let b = side(tmp.path(), "bridge");
    let now = (super::peer::system_ms() / 1000) as i64;
    // Never set: nothing to do.
    let none = bridge_from(&b, Env { name: "Shed".into(), ..Default::default() }, Arc::new(Ntfy::new().unwrap()));
    assert_eq!(none.pair_from_env().await.unwrap(), FromEnv::NoCode);
    // Made more than an hour ago and never used: skipped, not waited on.
    let old = PairCode::new(None, now - 2 * 3600).text();
    let stale = bridge_from(&b, Env { name: "Shed".into(), pair_code: Some(old.clone()), ..Default::default() }, Arc::new(Ntfy::new().unwrap()));
    let out = tokio::time::timeout(Duration::from_secs(2), stale.pair_from_env()).await.unwrap().unwrap();
    assert_eq!(out, FromEnv::Expired);
    // Not a code at all: said plainly.
    let junk = bridge_from(&b, Env { name: "Shed".into(), pair_code: Some("hello".into()), ..Default::default() }, Arc::new(Ntfy::new().unwrap()));
    assert!(junk.pair_from_env().await.is_err());
    assert!(super::run::USED_UP.contains("can be removed from the container"));
}

#[test]
fn the_ignored_sign_in_line_names_the_computer_and_its_version() {
    use super::run::account_sign_in_note;
    let old = account_sign_in_note("Desk", "0.2.29");
    assert!(old.contains("Platter 0.2.29 on Desk") && old.contains("before 0.2.30") && old.contains("Update Platter"), "{old}");
    let unknown = account_sign_in_note("", "");
    assert!(unknown.contains("a computer") && unknown.contains("older than 0.2.30"), "{unknown}");
    // A build that stopped sending it isn't called older.
    for v in ["0.2.30", "0.2.31", "1.0.0"] {
        let line = account_sign_in_note("Desk", v);
        assert!(line.contains(&format!("Platter {v} on Desk")) && !line.contains("older") && !line.contains("before"), "{line}");
    }
}

#[tokio::test]
async fn an_existing_bridges_account_sign_in_is_given_up_once() {
    let tmp = tempfile::tempdir().unwrap();
    let b = side(tmp.path(), "bridge");
    // Left by an older desktop.
    b.keys.set(ACCOUNT_TOKEN, &Token::new(PLEX_TOKEN).unwrap()).unwrap();
    b.keys.set(crate::plex::keychain::SERVER_TOKEN, &Token::new(PLEX_TOKEN).unwrap()).unwrap();
    let bridge = bridge_from(&b, Env { name: "Shed".into(), ..Default::default() }, Arc::new(Ntfy::new().unwrap()));
    bridge.migrate_plex().await;
    assert!(b.keys.get(ACCOUNT_TOKEN).unwrap().is_none());
    assert!(b.keys.get(crate::plex::keychain::SERVER_TOKEN).unwrap().is_none());
    // Once: the Bridge's own sign-in later (plex.tv/link) is kept.
    b.keys.set(ACCOUNT_TOKEN, &Token::new("bridge-own-device-token").unwrap()).unwrap();
    b.db.write(|c| crate::db::store::kv_set(c, super::run::PLEX_OWN_KEY, "1")).unwrap();
    bridge.migrate_plex().await;
    assert_eq!(b.keys.get(ACCOUNT_TOKEN).unwrap().unwrap().expose(), "bridge-own-device-token");
}

#[test]
fn the_keys_file_is_only_for_the_bridge() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("keys.json");
    let keys = super::keys::FileKeys::new(path.clone());
    keys.set(ACCOUNT_TOKEN, &Token::new("t1").unwrap()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let _ = keys.get(ACCOUNT_TOKEN).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600, "put right again");
    }
    assert_eq!(keys.get(ACCOUNT_TOKEN).unwrap().unwrap().expose(), "t1");
    assert!(!path.with_extension("tmp").exists());
}

#[test]
fn the_music_mount_is_matched_against_plexs_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let mount = tmp.path().join("music");
    for f in ["Northlight/First/01.flac", "Northlight/First/02.flac", "Quiet Hours/Low/01.flac"] {
        let p = mount.join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, b"").unwrap();
    }
    let files: Vec<String> = ["/data/media/Music/Northlight/First/01.flac", "/data/media/Music/Northlight/First/02.flac", "/data/media/Music/Quiet Hours/Low/01.flac", "/data/media/Music/Gone/x.flac"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let got = super::run::suggest_plex_path(&files, &mount, |p| p.exists());
    assert_eq!(got.as_deref(), Some("/data/media/Music"));
    // Mounted one folder lower (just one artist): still the right start.
    let low = super::run::suggest_plex_path(&files[..2], &mount.join("Northlight"), |p| p.exists());
    assert_eq!(low.as_deref(), Some("/data/media/Music/Northlight"));
    // Plex on Windows.
    let win = vec![r"D:\Media\Music\Northlight\First\01.flac".to_string()];
    assert_eq!(super::run::suggest_plex_path(&win, &mount, |p| p.exists()).as_deref(), Some(r"D:\Media\Music"));
    // Nothing in common: no guess.
    assert!(super::run::suggest_plex_path(&files, &tmp.path().join("empty"), |p| p.exists()).is_none());
    assert!(super::run::suggest_plex_path(&[], &mount, |p| p.exists()).is_none());
}

#[test]
fn the_status_page_is_plain_and_only_what_it_says() {
    let tmp = tempfile::tempdir().unwrap();
    let b = side(tmp.path(), "bridge");
    let bridge = bridge_from(&b, Env { name: "<Shed>".into(), ..Default::default() }, Arc::new(Ntfy::new().unwrap()));
    let (code, kind, page) = super::health::answer(&bridge, "GET / HTTP/1.1\r\n", 0);
    assert_eq!((code, kind), ("200 OK", "text/html; charset=utf-8"));
    assert!(page.contains("&lt;Shed&gt;") && !page.contains("<Shed>"), "{page}");
    assert_eq!(super::health::answer(&bridge, "GET /status HTTP/1.1\r\n", 0).1, "text/plain; charset=utf-8");
    assert_eq!(super::health::answer(&bridge, "GET /keys.json HTTP/1.1\r\n", 0).0, "404 Not Found");
    assert_eq!(super::health::answer(&bridge, "POST /health HTTP/1.1\r\n", 0).0, "404 Not Found");
    assert!(super::health::answer(&bridge, "GET /health HTTP/1.1\r\n", 0).0.starts_with("200"));
}

// ---------------------------------------------------------------- lyrics for every song

fn desktop_at(d: &End, clock: Arc<std::sync::atomic::AtomicU64>) -> Arc<Desktop> {
    Desktop::new(DesktopDeps {
        db: d.db.clone(),
        keys: d.keys.clone(),
        relays: Arc::new(Ntfy::new().unwrap()),
        clock: Arc::new(move || clock.load(std::sync::atomic::Ordering::SeqCst)),
        store: d.store.clone(),
        lidarr: d.lidarr.clone(),
        plex: None,
        name: Arc::new(|| "Desk".to_string()),
    })
}

fn lyrics_status(state: Option<super::wire::LyricsState>) -> Msg {
    Msg::Status(Box::new(super::wire::BridgeStatus {
        name: "Shed Bridge".into(),
        version: "0.2.34".into(),
        lyrics: state.map(|state| super::wire::LyricsLine { state, ..Default::default() }),
        ..Default::default()
    }))
}

#[tokio::test]
async fn computers_leave_the_batch_to_a_bridge_only_while_it_answers_and_is_well() {
    use super::wire::LyricsState;
    let tmp = tempfile::tempdir().unwrap();
    let d = side(tmp.path(), "desk");
    let clock = Arc::new(std::sync::atomic::AtomicU64::new(NOW));
    let desk = desktop_at(&d, clock.clone());
    assert!(!desk.lyrics_takes_over(), "no Bridge");
    let (link, _) = pair_links();
    desk.wire.links.add(&link, "Shed Bridge", "0.2.34", (NOW / 1000) as i64).unwrap();
    desk.handle(&link, lyrics_status(Some(LyricsState::Working))).await;
    assert!(desk.lyrics_takes_over());
    for s in [LyricsState::Waiting, LyricsState::Downloading, LyricsState::Busy, LyricsState::Done] {
        desk.handle(&link, lyrics_status(Some(s))).await;
        assert!(desk.lyrics_takes_over(), "{s:?}");
    }
    // A Bridge from before Lyrics for every song never holds a computer back.
    desk.handle(&link, lyrics_status(None)).await;
    assert!(!desk.lyrics_takes_over(), "an older Bridge");
    // Nor one that can't do it.
    for s in [LyricsState::Problem, LyricsState::NoMusic, LyricsState::Unavailable, LyricsState::Off] {
        desk.handle(&link, lyrics_status(Some(s))).await;
        assert!(!desk.lyrics_takes_over(), "{s:?}");
    }
    // Gone quiet in the night (not heard from in over two hours): the computer carries on.
    desk.handle(&link, lyrics_status(Some(LyricsState::Working))).await;
    clock.fetch_add(3 * 3600 * 1000, std::sync::atomic::Ordering::SeqCst);
    assert!(!desk.lyrics_takes_over(), "offline");
    desk.handle(&link, lyrics_status(Some(LyricsState::Working))).await;
    assert!(desk.lyrics_takes_over(), "back");
    // A server busy for hours on end: the computer takes its batch back.
    desk.handle(&link, lyrics_status(Some(LyricsState::Busy))).await;
    assert!(desk.lyrics_takes_over(), "busy a while");
    clock.fetch_add(7 * 3600 * 1000, std::sync::atomic::Ordering::SeqCst);
    desk.handle(&link, lyrics_status(Some(LyricsState::Busy))).await;
    assert!(!desk.lyrics_takes_over(), "busy for over six hours");
    desk.handle(&link, lyrics_status(Some(LyricsState::Working))).await;
    assert!(desk.lyrics_takes_over(), "working again");
    // Switched off in Settings.
    let mut s = crate::settings::load(&d.db);
    s.bridge_lyrics = false;
    crate::settings::save(&d.db, &s).unwrap();
    assert!(!desk.lyrics_takes_over());
    // What the computer sends the Bridge says so, with its night hours.
    let cfg = desk.config().await;
    assert_eq!(cfg.lyrics, Some(false));
    assert_eq!(cfg.lyrics_hours, super::wire::NightHours::Night);
    assert_eq!(cfg.lidarr, Some(true));
}

fn three_songs(db: &DbHandle) {
    db.write(|c| {
        c.execute_batch(
            "INSERT INTO tracks (id, title, album_id, album_title, artist_id, artist_title, duration_ms, part_key)
             VALUES ('t1', 'One', 'al', 'Late', 'a', 'Night Band', 500, '/p/t1'),
                    ('t2', 'Two', 'al', 'Late', 'a', 'Night Band', 500, '/p/t2'),
                    ('t3', 'Three', 'al', 'Late', 'a', 'Night Band', 500, '/p/t3');",
        )?;
        Ok(())
    })
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_cant_write_lyrics_asks_the_bridge_ahead_and_not_too_often() {
    use super::wire::LyricsState;
    use std::sync::atomic::{AtomicU64, Ordering};
    let ntfy = FakeNtfy::start().await;
    let tmp = tempfile::tempdir().unwrap();
    let d = side(tmp.path(), "phone");
    three_songs(&d.db);
    // The user wrote their own lyrics for t3 on this phone.
    d.db.write(|c| crate::lyrics::user::put(c, "t3", "[00:01.00]my own words", true, 5)).unwrap();
    let clock = Arc::new(AtomicU64::new(NOW));
    let phone = desktop_at(&d, clock.clone());
    let ask = || async { phone.want_lyrics("t1".into(), vec!["t2".into(), "t3".into(), "../bad".into()], None).await.ids };
    assert!(ask().await.is_empty(), "no Bridge");
    let (mut link, _) = pair_links();
    link.relay = ntfy.url.clone();
    phone.wire.links.add(&link, "Shed Bridge", "0.2.44", (NOW / 1000) as i64).unwrap();
    for s in [LyricsState::Off, LyricsState::NoMusic, LyricsState::Unavailable, LyricsState::Problem] {
        phone.handle(&link, lyrics_status(Some(s))).await;
        assert!(ask().await.is_empty(), "{s:?}: the Bridge can't write them down");
    }
    phone.handle(&link, lyrics_status(None)).await;
    assert!(ask().await.is_empty(), "an older Bridge");
    // Waiting for its night hours is fine: an ask doesn't wait for them.
    phone.handle(&link, lyrics_status(Some(LyricsState::Waiting))).await;
    let before = ntfy.published().len();
    assert_eq!(ask().await, ["t1", "t2"], "the song with lyrics here and the bad id are left out");
    assert!(ntfy.published().len() > before, "the ask went to the relay");
    assert!(phone.lyrics_asked("t1") && phone.lyrics_asked("t2") && !phone.lyrics_asked("t3"));
    // Asked lately: playing the next song doesn't ask again.
    let sent = ntfy.published().len();
    assert!(ask().await.is_empty());
    assert!(phone.want_lyrics("t2".into(), vec![], None).await.ids.is_empty());
    assert_eq!(ntfy.published().len(), sent);
    // "Writing down the words" stops after ten minutes; half an hour on, it's asked again.
    clock.fetch_add(11 * 60 * 1000, Ordering::SeqCst);
    assert!(!phone.lyrics_asked("t1"));
    clock.fetch_add(20 * 60 * 1000, Ordering::SeqCst);
    phone.handle(&link, lyrics_status(Some(LyricsState::Working))).await;
    assert_eq!(ask().await, ["t1", "t2"]);
    // Not heard from in hours: nothing goes.
    clock.fetch_add(3 * 3600 * 1000, Ordering::SeqCst);
    assert!(ask().await.is_empty(), "offline");
    phone.handle(&link, lyrics_status(Some(LyricsState::Working))).await;
    // Lyrics for every song switched off on the computer.
    let mut s = crate::settings::load(&d.db);
    s.bridge_lyrics = false;
    crate::settings::save(&d.db, &s).unwrap();
    assert!(ask().await.is_empty(), "switched off");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_computer_that_hears_the_voice_is_asked_before_the_bridge_and_the_bridge_covers_what_it_didnt_do() {
    use super::desktop::{ComputerAsk, WantedLyrics};
    use super::wire::LyricsState;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    let ntfy = FakeNtfy::start().await;
    let tmp = tempfile::tempdir().unwrap();
    let d = side(tmp.path(), "phone");
    three_songs(&d.db);
    let clock = Arc::new(AtomicU64::new(NOW));
    let phone = desktop_at(&d, clock.clone());
    let got: Arc<parking_lot::Mutex<Vec<Vec<String>>>> = Arc::default();
    let takes = Arc::new(AtomicBool::new(true));
    let computer: ComputerAsk = {
        let (got, takes) = (got.clone(), takes.clone());
        Arc::new(move |ids| {
            let (got, takes) = (got.clone(), takes.clone());
            Box::pin(async move {
                let on = takes.load(Ordering::SeqCst);
                if on {
                    got.lock().push(ids);
                }
                on
            })
        })
    };
    // No Bridge at all: the computer is still asked.
    let w = phone.want_lyrics("t1".into(), vec!["t2".into()], Some(&computer)).await;
    assert_eq!(w, WantedLyrics { ids: vec!["t1".into(), "t2".into()], by_computer: true });
    assert_eq!(got.lock().len(), 1);
    assert!(phone.lyrics_asked("t1"), "Writing down the words shows for a computer's ask too");
    // Asked lately: not again, from either.
    assert!(phone.want_lyrics("t1".into(), vec!["t2".into()], Some(&computer)).await.ids.is_empty());
    assert_eq!(got.lock().len(), 1);

    let (mut link, _) = pair_links();
    link.relay = ntfy.url.clone();
    phone.wire.links.add(&link, "Shed Bridge", "0.2.44", (NOW / 1000) as i64).unwrap();
    phone.handle(&link, lyrics_status(Some(LyricsState::Working))).await;
    // A minute on, the playing song's words haven't come: the computer went
    // off, and the Bridge is asked for what's left (not a song skipped past).
    let before = ntfy.published().len();
    assert_eq!(phone.computer_fell_through(vec!["t1".into(), "t2".into()], false).await, ["t2"]);
    assert!(ntfy.published().len() > before, "the ask went to the Bridge");
    assert_eq!(phone.computer_fell_through(vec!["t1".into(), "t2".into()], true).await, ["t1", "t2"]);
    // The playing song's words came: the computer is on it, nothing more goes.
    d.db.write(|c| crate::lyrics::user::put(c, "t1", "[00:01.00]words from the computer", true, 5)).unwrap();
    let before = ntfy.published().len();
    assert!(phone.computer_fell_through(vec!["t1".into(), "t2".into()], true).await.is_empty());
    assert_eq!(ntfy.published().len(), before);

    // Half an hour on, the computer is off (doesn't take it): the Bridge does.
    clock.fetch_add(31 * 60 * 1000, Ordering::SeqCst);
    phone.handle(&link, lyrics_status(Some(LyricsState::Working))).await;
    takes.store(false, Ordering::SeqCst);
    let before = ntfy.published().len();
    let w = phone.want_lyrics("t2".into(), vec!["t3".into()], Some(&computer)).await;
    assert_eq!(w, WantedLyrics { ids: vec!["t2".into(), "t3".into()], by_computer: false });
    assert!(ntfy.published().len() > before);
    assert_eq!(got.lock().len(), 1);

    // Neither took it (the Bridge stopped answering): nothing counts as asked.
    clock.fetch_add(3 * 3600 * 1000, Ordering::SeqCst);
    assert!(phone.want_lyrics("t3".into(), vec![], Some(&computer)).await.ids.is_empty());
    assert!(!phone.lyrics_asked("t3"));
    // So once the Bridge answers again, the same song goes at once.
    phone.handle(&link, lyrics_status(Some(LyricsState::Working))).await;
    assert_eq!(phone.want_lyrics("t3".into(), vec![], Some(&computer)).await.ids, ["t3"]);
}

#[test]
fn an_ask_keeps_valid_ids_once_each_in_order_and_at_most_six() {
    let ids: Vec<String> = ["x1", "x2", "x1", "../x", "", "x3", "x4", "x5", "x6", "x7"].map(String::from).to_vec();
    assert_eq!(super::lyrics::want_ids(ids), ["x1", "x2", "x3", "x4", "x5", "x6"]);
}

#[tokio::test]
async fn lyrics_the_bridge_made_reach_a_computer_and_the_users_own_still_win() {
    use crate::sync::store::TRANSCRIPTS;
    let tmp = tempfile::tempdir().unwrap();
    let d = side(tmp.path(), "desk");
    three_songs(&d.db);
    // The user wrote their own lyrics for t2 here.
    d.db.write(|c| crate::lyrics::user::put(c, "t2", "my own words", true, 5)).unwrap();
    // The Bridge (its own store and library) made t1 and t2.
    let bdb = DbHandle::open(tmp.path().join("b.db")).unwrap();
    three_songs(&bdb);
    let bstore = SyncStore::new(bdb.clone(), "bridge-00aa");
    for id in ["t1", "t2"] {
        crate::sync::transcripts::saved(&bstore, &bdb, id, "[00:01.00]<00:01.00>Night <00:01.30>song", "small", 100).unwrap();
    }
    let desk = desktop_at(&d, Arc::new(std::sync::atomic::AtomicU64::new(NOW)));
    let got: Arc<parking_lot::Mutex<Vec<(String, bool)>>> = Arc::default();
    {
        let g = got.clone();
        desk.set_on_lyrics(Arc::new(move |c| g.lock().extend(c)));
    }
    let (link, _) = pair_links();
    desk.wire.links.add(&link, "Shed Bridge", "0.2.34", (NOW / 1000) as i64).unwrap();
    desk.handle(&link, Msg::Entries { entries: bstore.entries(&[TRANSCRIPTS.name()]).unwrap() }).await;
    let own = |id: &str| d.db.read(|c| crate::lyrics::user::get(c, id)).unwrap();
    let t1 = own("t1").expect("the Bridge's lyrics are here");
    assert_eq!(t1.auto.as_deref(), Some("small"));
    assert!(t1.text.contains("Night"));
    assert_eq!(own("t2").unwrap().text, "my own words", "the user's own lyrics win");
    assert_eq!(*got.lock(), vec![("t1".to_string(), true), ("t2".to_string(), true)], "the lyrics view hears about both: t2's words get their timing");
    assert!(d.store.has_entry(&TRANSCRIPTS, "t1|small").unwrap(), "kept for the user's other devices");
    // What it tells the Bridge it has: its own lyrics, not what the Bridge made.
    let have = super::desktop::have_list(&d.db, &d.store).unwrap();
    assert_eq!(have, vec!["t2".to_string()]);
    // A song transcribed on this computer (the Bridge hadn't got to it) is listed too.
    d.db.write(|c| crate::lyrics::transcribe::store::save(c, "t3", "[00:01.00]words", "small", 6).map(|_| ())).unwrap();
    assert_eq!(super::desktop::have_list(&d.db, &d.store).unwrap(), vec!["t2".to_string(), "t3".to_string()]);
}

#[tokio::test]
async fn lidarr_from_anywhere_off_stops_the_bridges_lidarr_work_and_the_route() {
    let tmp = tempfile::tempdir().unwrap();
    let b = side(tmp.path(), "bridge");
    let env = Env { name: "Shed Bridge".into(), lidarr_url: Some(ENV_LIDARR.into()), lidarr_key: Some(ENV_KEY.into()), ..Default::default() };
    let bridge = bridge_from(&b, env.clone(), Arc::new(Ntfy::new().unwrap()));
    assert!(bridge.lidarr_on(), "on until a computer says otherwise");
    let cfg = super::wire::BridgeConfig { desktop: "Desk".into(), lidarr: Some(false), ..Default::default() };
    bridge.apply_config(&cfg).await.unwrap();
    assert!(!bridge.lidarr_on());
    // Paired, so the catch-up would otherwise run.
    let (_, blink) = pair_links();
    bridge.wire.links.add(&blink, "Desk", "0.2.34", (NOW / 1000) as i64).unwrap();
    assert!(bridge.catch_up_once().await.is_none());
    assert_eq!(bridge.status().doing, super::run::LIDARR_OFF);
    // Kept across a restart.
    drop(bridge);
    let again = bridge_from(&b, env, Arc::new(Ntfy::new().unwrap()));
    assert!(!again.lidarr_on());
    // A computer from before the switch sends nothing for it: on.
    again.apply_config(&super::wire::BridgeConfig::default()).await.unwrap();
    assert!(again.lidarr_on());
    // On the computer, the switch off means no route through the Bridge.
    let d = side(tmp.path(), "desk");
    let desk = desktop_at(&d, Arc::new(std::sync::atomic::AtomicU64::new(NOW)));
    let (link, _) = pair_links();
    desk.wire.links.add(&link, "Shed Bridge", "0.2.34", (NOW / 1000) as i64).unwrap();
    desk.handle(&link, lyrics_status(None)).await;
    assert!(!desk.route().unwrap().whole_asks(), "a Bridge that never said so gets it step by step");
    let hello = Msg::Hello { name: "Shed Bridge".into(), version: "0.2.50".into(), music: Default::default(), waves: false, radar: false, imports: false, asks: true, device: String::new() };
    desk.handle(&link, hello).await;
    assert!(desk.route().unwrap().whole_asks());
    let mut s = crate::settings::load(&d.db);
    s.bridge_lidarr = false;
    crate::settings::save(&d.db, &s).unwrap();
    assert!(desk.route().is_none());
}

#[tokio::test]
async fn only_a_device_with_lidarr_set_up_changes_the_bridges_lidarr() {
    let tmp = tempfile::tempdir().unwrap();
    let b = side(tmp.path(), "bridge");
    let bridge = bridge_from(&b, Env { name: "Shed Bridge".into(), ..Default::default() }, Arc::new(Ntfy::new().unwrap()));
    let desk = super::wire::BridgeConfig { desktop: "Desk".into(), lidarr_url: "http://10.20.30.40:8686".into(), lidarr: Some(false), ..Default::default() };
    bridge.apply_config(&desk).await.unwrap();
    assert!(!bridge.lidarr_on());
    // A phone (or someone else signed in on a computer) sends no Lidarr:
    // the switch and the address stay as the desk set them.
    let phone = super::wire::BridgeConfig { desktop: "Phone".into(), lidarr: Some(true), ..Default::default() };
    bridge.apply_config(&phone).await.unwrap();
    assert!(!bridge.lidarr_on());
    assert_eq!(crate::settings::load(&b.db).lidarr_url, "http://10.20.30.40:8686");
}

#[tokio::test]
async fn someone_who_doesnt_own_the_server_hands_the_bridge_no_lidarr() {
    let tmp = tempfile::tempdir().unwrap();
    let d = side(tmp.path(), "desk");
    let mut s = crate::settings::load(&d.db);
    s.lidarr_url = "http://10.20.30.40:8686".into();
    crate::settings::save(&d.db, &s).unwrap();
    d.lidarr.set_key(Some("abc123")).unwrap();
    let desk = desktop_at(&d, Arc::new(std::sync::atomic::AtomicU64::new(NOW)));
    let cfg = desk.config().await;
    assert_eq!(cfg.lidarr_url, "http://10.20.30.40:8686");
    assert_eq!(cfg.lidarr_key.as_deref(), Some("abc123"));
    d.lidarr.set_owner(false);
    let cfg = desk.config().await;
    assert!(cfg.lidarr_url.is_empty() && cfg.lidarr_key.is_none(), "{:?}", cfg.lidarr_url);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_bridges_lyrics_travel_to_a_paired_device_sealed() {
    use crate::sync::store::TRANSCRIPTS;
    let ntfy = FakeNtfy::start().await;
    let tmp = tempfile::tempdir().unwrap();
    let relays: Arc<dyn RelayFactory> = Arc::new(Ntfy::new().unwrap());
    let b = side(tmp.path(), "bridge");
    three_songs(&b.db);
    let env = Env { name: "Shed Bridge".into(), relay: Some(ntfy.url.clone()), ..Default::default() };
    let bridge = bridge_from(&b, env, relays.clone());
    let (stop_tx, stop) = tokio::sync::watch::channel(false);
    tokio::spawn(bridge.clone().run(stop));
    until("the Bridge's own code", || bridge.shown_code().is_some()).await;
    let code = bridge.shown_code().unwrap();
    let p = side(tmp.path(), "phone");
    three_songs(&p.db);
    let mut ps = crate::settings::load(&p.db);
    ps.listen_relay = ntfy.url.clone();
    crate::settings::save(&p.db, &ps).unwrap();
    let phone = desktop_for(&p, "Adam's phone", relays.clone());
    tokio::spawn(phone.clone().run());
    tokio::time::timeout(Duration::from_secs(30), phone.join_bridge(&code)).await.unwrap().unwrap();
    until("the Bridge answering", || phone.overview().bridges.first().is_some_and(|x| x.online)).await;
    // The Bridge transcribes a song in the night: it reaches the phone.
    crate::sync::transcripts::saved(&b.store, &b.db, "t1", "[00:01.00]<00:01.00>Quiet <00:01.40>Hours", "small", 100).unwrap();
    until("the lyrics on the phone", || p.db.read(|c| crate::lyrics::user::get(c, "t1")).unwrap().is_some()).await;
    assert!(p.store.has_entry(&TRANSCRIPTS, "t1|small").unwrap());
    for m in ntfy.published() {
        assert!(!m.body.contains("Quiet") && !m.body.contains("t1|small"), "lyrics travelled in the clear");
    }
    let _ = stop_tx.send(true);
}

struct FollowIds;

#[async_trait]
impl ArtistMbid for FollowIds {
    async fn artist_mbid(&self, _artist_id: &str, name: &str) -> Option<String> {
        (name == "Northlight").then(|| NORTHLIGHT_MBID.to_string())
    }
}

struct NoTop;

impl crate::radar::TopPlayed for NoTop {
    fn top(&self, _: usize) -> Vec<crate::radar::RadarArtist> {
        Vec::new()
    }
}

struct NoEvents;

impl crate::plex::state::EventSink for NoEvents {
    fn emit(&self, _: &str, _: serde_json::Value) {}
}

const NORTHLIGHT_MBID: &str = "aaaaaaaa-1111-2222-3333-444444444444";
const PAPER_MOON: &str = "bbbbbbbb-1111-2222-3333-444444444444";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_bridge_gets_the_followed_artists_sealed_and_its_requests_show_on_the_device() {
    use crate::lidarr::request::RequestRecord;
    use crate::lidarr::status::RequestState;
    use crate::radar::{Radar, RadarDeps};
    use crate::social::follows::{FollowStore, FollowedArtist, KvFollows};
    let ntfy = FakeNtfy::start().await;
    let tmp = tempfile::tempdir().unwrap();
    let relays: Arc<dyn RelayFactory> = Arc::new(Ntfy::new().unwrap());

    // The device follows Northlight, and gets new albums.
    let d = side(tmp.path(), "desk");
    let mut s = crate::settings::load(&d.db);
    s.lidarr_url = LIDARR_URL.into();
    s.release_radar = true;
    s.follow_get = true;
    s.auto_request_cap = 2;
    crate::settings::save(&d.db, &s).unwrap();
    d.lidarr.set_key(Some(LIDARR_KEY)).unwrap();
    let follows = KvFollows(d.db.clone());
    follows
        .save(&[
            FollowedArtist { id: "ar1".into(), title: "Northlight".into(), thumb: None, followed_at: 7, just_show: false, mbid: None },
            FollowedArtist { id: "ar2".into(), title: "Harbor Sound".into(), thumb: None, followed_at: 8, just_show: true, mbid: None },
        ])
        .unwrap();
    let radar = Radar::new(RadarDeps {
        db: d.db.clone(),
        mb: Arc::new(NoMb),
        mbids: Arc::new(FollowIds),
        follows: Arc::new(KvFollows(d.db.clone())),
        top: Arc::new(NoTop),
        lidarr: Arc::new(d.lidarr.clone()),
        notifier: Arc::new(Quiet),
        events: Arc::new(NoEvents),
        usable: Arc::new(|| true),
        private_session: Arc::default(),
        clock: Arc::new(crate::db::queries::now_s),
    });
    // Its daily look found Northlight's MusicBrainz id.
    radar.check().await.unwrap();
    let desk = desktop_for(&d, "Desk", relays.clone());
    desk.set_radar(radar);
    tokio::spawn(desk.clone().run());
    let start = desk.pair_start(Some(ntfy.url.clone())).unwrap();

    // The Bridge asked for Paper Moon earlier, while the device was closed.
    let b = side(tmp.path(), "bridge");
    b.web.route("/api/v1/system/status", None, 200, r#"{"appName": "Lidarr", "version": "2.8.2"}"#);
    let now = crate::db::queries::now_s();
    let asked = RequestRecord {
        id: "bridge-req-1".into(),
        release_group_id: PAPER_MOON.into(),
        title: "Paper Moon".into(),
        artist: "Northlight".into(),
        artist_id: Some("ar1".into()),
        artist_mbid: None,
        state: RequestState::Downloading,
        destination: None,
        lidarr_album_id: Some(41),
        added_artist: false,
        already_in_lidarr: false,
        created_at: now,
        updated_at: now,
        message: None,
        notes: vec![],
        auto: true,
        protected: false,
        progress: None,
        searched_at: None,
        searches: 0,
        next_search_at: None,
        attempts: 0,
        quick: false,
        cleared: Vec::new(),
        practiced_clears: Vec::new(),
        clear_fails: 0,
        clear_after: None,
        wait_until: None,
        bad: Vec::new(),
        stuck_since: None,
        had: false,
        comes_out: None,
        blocked: None,
        dropping: None,
        dropped: Vec::new(),
    };
    let json = serde_json::to_string(&vec![asked.clone()]).unwrap();
    b.db.write(|c| crate::db::store::kv_set(c, "lidarr.requests", &json)).unwrap();
    crate::radar::bridge::note_made(&b.db, &[asked], now).unwrap();
    let env = Env { data: tmp.path().join("bridge-data"), name: "Shed Bridge".into(), pair_code: Some(start.code.clone()), ..Default::default() };
    let bridge = bridge_from(&b, env, relays.clone());
    bridge.set_radar(Radar::new(crate::radar::bridge::deps(
        b.db.clone(),
        Arc::new(NoMb),
        Arc::new(b.lidarr.clone()),
        Arc::new(NoEvents),
        Arc::new(Quiet),
        Arc::new(crate::db::queries::now_s),
    )));
    assert_eq!(tokio::time::timeout(Duration::from_secs(20), bridge.pair_from_env()).await.unwrap().unwrap(), FromEnv::Paired);
    let (stop_tx, stop) = tokio::sync::watch::channel(false);
    tokio::spawn(bridge.clone().run(stop));

    // The Bridge says it runs the daily look; the device hands over who it follows.
    until("the follows on the Bridge", || !crate::radar::bridge::plan(&b.db).follows.is_empty()).await;
    let plan = crate::radar::bridge::plan(&b.db);
    assert!(plan.on);
    assert_eq!(plan.cap, 2);
    assert_eq!(
        plan.follows,
        vec![crate::radar::bridge::PlanFollow { id: "ar1".into(), title: "Northlight".into(), mbid: Some(NORTHLIGHT_MBID.into()), followed_at: 7 }],
        "only the follows that get new albums"
    );
    let bs = crate::settings::load(&b.db);
    assert!(bs.release_radar && bs.follow_get);
    // What the Bridge asked for shows in the device's Requests.
    until("the Bridge's request on the device", || d.lidarr.requests().iter().any(|r| r.release_group_id == PAPER_MOON)).await;
    let r = d.lidarr.requests().into_iter().find(|r| r.release_group_id == PAPER_MOON).unwrap();
    assert_eq!((r.title.as_str(), r.state, r.auto), ("Paper Moon", RequestState::Downloading, true));
    assert_eq!(d.lidarr.requests().len(), 1);

    // Nothing changed: nothing is sent again. Turned off here: the Bridge stops.
    let before = ntfy.published().len();
    desk.send_radar_plan().await;
    assert_eq!(ntfy.published().len(), before);
    let mut s = crate::settings::load(&d.db);
    s.follow_get = false;
    crate::settings::save(&d.db, &s).unwrap();
    desk.send_radar_plan().await;
    until("the Bridge's look off", || !crate::settings::load(&b.db).release_radar).await;
    assert!(crate::radar::bridge::plan(&b.db).follows.is_empty());

    for m in &ntfy.published() {
        for secret in ["Northlight", "Paper Moon", NORTHLIGHT_MBID] {
            assert!(!m.body.contains(secret), "{secret} travelled in the clear");
        }
    }
    let _ = stop_tx.send(true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_connected_accounts_sign_in_goes_to_the_bridge_sealed() {
    use crate::import::server::device::{Courier, Miss};
    use crate::import::server::{Request, tests as account};
    let ntfy = FakeNtfy::start().await;
    let tmp = tempfile::tempdir().unwrap();
    let relays: Arc<dyn RelayFactory> = Arc::new(Ntfy::new().unwrap());
    let b = side(tmp.path(), "bridge");
    let env = Env { name: "Shed Bridge".into(), relay: Some(ntfy.url.clone()), ..Default::default() };
    let bridge = bridge_from(&b, env, relays.clone());
    let host = account::bare_host(&b.db, b.keys.clone(), &b.lidarr);
    bridge.set_imports(host.clone());
    let (stop_tx, stop) = tokio::sync::watch::channel(false);
    tokio::spawn(bridge.clone().run(stop));
    until("the Bridge's own code", || bridge.shown_code().is_some()).await;
    let code = bridge.shown_code().unwrap();
    let p = side(tmp.path(), "phone");
    let mut ps = crate::settings::load(&p.db);
    ps.listen_relay = ntfy.url.clone();
    crate::settings::save(&p.db, &ps).unwrap();
    let phone = desktop_for(&p, "Adam's phone", relays.clone());
    tokio::spawn(phone.clone().run());
    tokio::time::timeout(Duration::from_secs(30), phone.join_bridge(&code)).await.unwrap().unwrap();
    until("a Bridge that can keep an account", || phone.sides().first().is_some_and(|s| s.online && s.line.is_none())).await;
    let link = phone.sides()[0].link.clone();

    // Someone else's is turned down with the reason.
    let theirs = Request::Take { handover: Box::new(account::a_handover("h1", "kim", "refresh-secret-1")) };
    let e = phone.ask(&link, theirs).await.unwrap_err();
    assert_eq!(e, Miss::Refused(crate::import::server::host::OTHER_USER.into()));
    assert!(!host.holding());

    let mine = Request::Take { handover: Box::new(account::a_handover("h2", "sam", "refresh-secret-2")) };
    assert_eq!(phone.ask(&link, mine).await.unwrap()["taken"], "h2");
    // The status says so by itself.
    until("the account in the Bridge's status", || phone.sides()[0].line.as_ref().is_some_and(|l| l.taken == "h2")).await;
    let view = phone.ask(&link, Request::View).await.unwrap();
    assert!(view["bring"]["summary"].is_object() && view["account"]["state"].is_string(), "{view}");
    phone.ask(&link, Request::SignOut).await.unwrap();
    until("signed out in the status", || phone.sides()[0].line.is_none()).await;
    // Unpaired by its last device, the Bridge doesn't go on by itself.
    let again = Request::Take { handover: Box::new(account::a_handover("h3", "sam", "refresh-secret-3")) };
    phone.ask(&link, again).await.unwrap();
    assert!(host.holding());
    phone.unpair(&link).await.unwrap();
    until("signed out after unpairing", || !host.holding()).await;
    // A link that's gone: it never left.
    assert!(matches!(phone.ask("nope", Request::View).await, Err(Miss::NotSent(_))));
    for m in ntfy.published() {
        assert!(!m.body.contains("refresh-secret") && !m.body.contains("handover"), "the sign-in travelled in the clear");
    }
    let _ = stop_tx.send(true);
}
