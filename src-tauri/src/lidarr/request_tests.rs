//! Requests against a faked Lidarr (with state) and a faked MusicBrainz.
//! Nothing here reaches a real Lidarr, Plex or MusicBrainz.

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use parking_lot::Mutex;
use serde_json::{Value, json};

use super::check::{PlexFile, PlexFiles};
use super::mbpick::MbGet;
use super::mbpick::tests::{ARTIST, FakeMb, OTHER, RG_BOOT, RG_EP, RG_SECOND, RG_SKETCH};
use super::request::{QUEUED_NOTE, RequestInput};
use super::status::RequestState;
use super::{ArtistMbid, Lidarr, LidarrDeps, PlexMusic};
use crate::artistinfo::http::HttpResponse;
use crate::db::DbHandle;
use crate::error::{AppError, AppResult};
use crate::plex::keychain::MemoryStore;
use crate::web::{Body, Method, Web, WebRequest};

/// A MusicBrainz that knows nothing.
pub struct NoMb;

#[async_trait]
impl MbGet for NoMb {
    async fn get(&self, _url: &str) -> AppResult<Option<Value>> {
        Ok(None)
    }
}

pub struct NoMbid;

#[async_trait]
impl ArtistMbid for NoMbid {
    async fn artist_mbid(&self, _artist_id: &str, _name: &str) -> Option<String> {
        None
    }
}

pub struct Mbid;

#[async_trait]
impl ArtistMbid for Mbid {
    async fn artist_mbid(&self, artist_id: &str, _name: &str) -> Option<String> {
        (artist_id == "ar1").then(|| ARTIST.to_string())
    }
}

/// Plex's files, out of reach while the faked Lidarr's `plex_down` is set.
struct Plex(Arc<FakeLidarr>);

#[async_trait]
impl PlexMusic for Plex {
    async fn music_files(&self) -> AppResult<PlexFiles> {
        if self.0.st.lock().plex_down {
            return Err(crate::error::AppError::Network("Platter can't reach your Plex server".into()));
        }
        Ok(PlexFiles {
            locations: vec!["/data/media/music".into()],
            files: vec![PlexFile { path: "/data/media/music/Northlight/First Light/01 Dawn.flac".into(), size: Some(31_000_111) }],
        })
    }
}

const ROOT: &str = "/downloads/lidarr";
const STAGING: &str = "/data/staging/music";

#[derive(Default)]
pub(super) struct State {
    pub(super) artists: Vec<Value>,
    pub(super) albums: Vec<Value>,
    pub(super) next_id: i64,
    /// Lidarr's metadata service is down.
    pub(super) lookup_down: bool,
    /// Lidarr's metadata has no such album.
    pub(super) lookup_empty: bool,
    /// A Lidarr that monitors more than it was told to on add.
    pub(super) monitor_extra_on_add: bool,
    pub(super) new_items_all: bool,
    pub(super) queue: Vec<Value>,
    pub(super) history: Vec<Value>,
    /// The root folder is the Plex music folder.
    pub(super) red: bool,
    /// Plex doesn't answer when the setup check reads its files.
    pub(super) plex_down: bool,
    pub(super) down: bool,
    /// Album list reads that come back empty after an add.
    pub(super) albums_delay: usize,
    /// Command list reads that still show the new artist's refresh running.
    /// While it runs the new albums have no length; when it ends Lidarr
    /// applies "monitor none" to them, as a real Lidarr does.
    pub(super) refresh_polls: usize,
    /// Lidarr also has the staging root.
    pub(super) staging: bool,
    /// Lidarr's roots are the staging folder (the lowest id) and a folder
    /// inside Plex's music folder, instead of the usual ones.
    pub(super) staging_first: bool,
    /// Artists on the import list exclusions (MusicBrainz ids).
    pub(super) exclusions: Vec<String>,
    /// Items on their way in the whole download queue.
    pub(super) queue_total: u64,
    /// Items stuck in the queue after a failed import, on top of those.
    pub(super) queue_stuck: u64,
    /// Free bytes on the root folder, when Lidarr says.
    pub(super) free_space: Option<i64>,
    /// Lidarr moves an album to its other edition after this many reads of it.
    pub(super) switch_after: Option<usize>,
    pub(super) album_reads: usize,
    /// Reads of this release group's album answer with a server error.
    pub(super) fail_album: Option<String>,
    /// Searches answer with a server error.
    pub(super) fail_search: bool,
    /// What the indexers have for any album (`GET /release`).
    pub(super) releases: Vec<Value>,
    /// The download client turns this many grabs down.
    pub(super) refuse_grabs: usize,
    /// The indexers take too long for the list of copies.
    pub(super) releases_down: bool,
    /// When the catalog says albums come out.
    pub(super) comes_out: Option<String>,
    /// Clearing a queue item answers with a server error.
    pub(super) refuse_clear: bool,
    /// Releases sent to the download client (guids).
    pub(super) grabbed: Vec<String>,
    /// What Lidarr sees in any folder it's asked about (`GET /filesystem`).
    pub(super) folders: Vec<String>,
    /// The artist's folder isn't there yet: Lidarr lists the one above.
    pub(super) no_folder: bool,
    /// Imported files (`GET /trackfile`).
    pub(super) track_files: Vec<Value>,
}

/// A faked Lidarr that keeps artists and albums. Logs method, path and body.
pub(super) struct FakeLidarr {
    pub(super) st: Mutex<State>,
    pub(super) log: Mutex<Vec<(Method, String, String)>>,
}

impl FakeLidarr {
    fn new() -> Arc<Self> {
        Arc::new(Self { st: Mutex::new(State { next_id: 100, ..Default::default() }), log: Mutex::new(vec![]) })
    }

    pub(super) fn writes(&self) -> Vec<(Method, String, String)> {
        self.log.lock().iter().filter(|(m, _, _)| *m != Method::Get).cloned().collect()
    }

    fn catalog(rgid: &str) -> Option<&'static str> {
        [(RG_SECOND, "Second Wind"), (RG_EP, "Small Hours"), (super::mbpick::tests::RG_SINGLE, "Second Wind"), ("10000000-0000-0000-0000-000000000001", "First Light")]
            .into_iter()
            .find(|(id, _)| *id == rgid)
            .map(|(_, t)| t)
    }

    fn handle(&self, method: Method, u: &url::Url, body: &str) -> (u16, Value) {
        let mut st = self.st.lock();
        let path = u.path().trim_start_matches("/api/v1");
        let q = |k: &str| u.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.to_string());
        match (method, path) {
            (Method::Get, "/system/status") => (200, json!({"appName": "Lidarr", "version": "2.8.2.4493"})),
            (Method::Get, "/rootfolder") => {
                // Red for everyone: Lidarr has no root folder to download into.
                if st.red {
                    return (200, json!([]));
                }
                if st.staging_first {
                    return (200, json!([
                        {"id": 2, "path": STAGING, "accessible": true, "defaultQualityProfileId": 2, "defaultMetadataProfileId": 3, "freeSpace": st.free_space},
                        {"id": 3, "path": "/data/media/music/Lidarr", "accessible": true, "defaultQualityProfileId": 2, "defaultMetadataProfileId": 3, "freeSpace": st.free_space}
                    ]));
                }
                let p = ROOT;
                let mut roots = vec![json!({"id": 1, "path": p, "accessible": true, "unmappedFolders": [{"name": "Elsewhere", "path": format!("{p}/Elsewhere")}],
                              "defaultQualityProfileId": 2, "defaultMetadataProfileId": 3, "freeSpace": st.free_space})];
                if st.staging {
                    roots.push(json!({"id": 2, "path": STAGING, "accessible": true, "defaultQualityProfileId": 2, "defaultMetadataProfileId": 3}));
                }
                (200, Value::Array(roots))
            }
            (Method::Get, "/artist") => (200, Value::Array(st.artists.clone())),
            (Method::Get, "/config/naming") => (200, json!({"renameTracks": false})),
            (Method::Get, "/config/metadataprovider") => (200, json!({"writeAudioTags": "no"})),
            (Method::Get, "/config/mediamanagement") => (200, json!({"deleteEmptyFolders": false, "recycleBin": "/recycle"})),
            (Method::Get, "/qualityprofile") => (200, json!([{"id": 2, "name": "Lossless", "upgradeAllowed": false}])),
            (Method::Get, "/importlist") => (200, json!([])),
            (Method::Get, "/metadataprofile") => (200, json!([{"id": 3, "name": "Standard"}])),
            (Method::Get, "/filesystem") => {
                let asked = q("path").unwrap_or_default();
                let at = if st.no_folder { super::modes::parent_raw(&asked).unwrap_or_default() } else { asked.trim_end_matches('/').to_string() };
                (200, json!({"directories": st.folders.iter().map(|n| json!({"type": "folder", "name": n, "path": format!("{at}/{n}/")})).collect::<Vec<_>>(), "files": []}))
            }
            (Method::Get, "/album/lookup") => {
                if st.lookup_down {
                    return (503, json!({"message": "Search failed. Unable to communicate with metadata service."}));
                }
                let rgid = q("term").unwrap_or_default().trim_start_matches("lidarr:").to_string();
                match Self::catalog(&rgid).filter(|_| !st.lookup_empty) {
                    Some(t) => (200, json!([{"id": 0, "title": t, "foreignAlbumId": rgid,
                        "artist": {"artistName": "Northlight", "foreignArtistId": ARTIST, "folder": "Northlight"}}])),
                    None => (200, json!([])),
                }
            }
            (Method::Get, "/album") => {
                if let Some(f) = q("foreignAlbumId") {
                    if st.fail_album.as_deref() == Some(f.as_str()) {
                        return (500, json!({"message": "Internal error"}));
                    }
                    return (200, Value::Array(st.albums.iter().filter(|a| a["foreignAlbumId"] == f.as_str()).cloned().collect()));
                }
                let out = st.comes_out.clone();
                for a in st.albums.iter_mut() {
                    a["releaseDate"] = json!(out);
                }
                let aid: i64 = q("artistId").and_then(|a| a.parse().ok()).unwrap_or(-1);
                if st.albums_delay > 0 {
                    st.albums_delay -= 1;
                    return (200, json!([]));
                }
                (200, Value::Array(st.albums.iter().filter(|a| a["artistId"] == aid).cloned().collect()))
            }
            (Method::Get, p) if p.starts_with("/album/") && p[7..].bytes().all(|b| b.is_ascii_digit()) => {
                let id: i64 = p[7..].parse().unwrap_or(-1);
                st.album_reads += 1;
                let switched = st.switch_after.is_some_and(|n| st.album_reads > n);
                match st.albums.iter().find(|a| a["id"] == id) {
                    Some(a) => {
                        let mut a = a.clone();
                        a["releases"] = json!([{"id": id * 10, "title": a["title"], "monitored": !switched, "trackCount": 10},
                                               {"id": id * 10 + 1, "title": a["title"], "monitored": switched, "trackCount": 14}]);
                        (200, a)
                    }
                    None => (404, json!({})),
                }
            }
            (Method::Get, p) if p.starts_with("/artist/") => {
                let id: i64 = p.trim_start_matches("/artist/").parse().unwrap_or(-1);
                match st.artists.iter().find(|a| a["id"] == id) {
                    Some(a) => (200, a.clone()),
                    None => (404, json!({})),
                }
            }
            (Method::Get, "/queue/details") => (200, Value::Array(st.queue.clone())),
            (Method::Delete, p) if p.starts_with("/queue/") && st.refuse_clear => (500, json!({"message": "Download client unavailable"})),
            (Method::Delete, p) if p.starts_with("/queue/") => {
                let id: i64 = p.trim_start_matches("/queue/").parse().unwrap_or(-1);
                let Some(at) = st.queue.iter().position(|q| q["id"] == id) else { return (404, json!({})) };
                let q = st.queue.remove(at);
                // As Lidarr does: the blocklisted download shows as failed.
                st.history.insert(0, json!({"id": 900 + id, "albumId": q["albumId"], "downloadId": q["downloadId"], "eventType": "downloadFailed"}));
                (200, json!({}))
            }
            (Method::Get, "/queue") => {
                let stuck: Vec<Value> = (0..st.queue_stuck).map(|i| json!({"id": 900 + i, "status": "completed", "trackedDownloadStatus": "warning", "trackedDownloadState": "importFailed"})).chain(st.queue.iter().cloned()).collect();
                (200, json!({"page": 1, "pageSize": 500, "totalRecords": st.queue_total + stuck.len() as u64, "records": stuck}))
            }
            (Method::Get, "/history/since") => (200, json!([])),
            (Method::Get, "/history") => (200, json!({"records": st.history.clone()})),
            (Method::Post, "/artist") => {
                let b: Value = serde_json::from_str(body).unwrap();
                st.next_id += 1;
                let id = st.next_id;
                let new_items = if st.new_items_all { "all" } else { b["monitorNewItems"].as_str().unwrap_or("all") };
                let artist = json!({"id": id, "artistName": b["artistName"], "foreignArtistId": b["foreignArtistId"],
                    "path": format!("{}/{}", b["rootFolderPath"].as_str().unwrap(), b["artistName"].as_str().unwrap()),
                    "monitored": b["monitored"], "monitorNewItems": new_items});
                st.artists.push(artist.clone());
                let extra = st.monitor_extra_on_add;
                for (rg, title) in [(RG_SECOND, "Second Wind"), (RG_EP, "Small Hours"), ("10000000-0000-0000-0000-000000000001", "First Light")] {
                    st.next_id += 1;
                    let nid = st.next_id;
                    st.albums.push(json!({"id": nid, "title": title, "foreignAlbumId": rg, "artistId": id,
                        "monitored": extra && rg == RG_EP, "statistics": {"trackFileCount": 0, "trackCount": 10, "percentOfTracks": 0}}));
                if st.refresh_polls > 0 {
                    let last = st.albums.len() - 1;
                    st.albums[last]["duration"] = json!(0);
                }
                }
                (201, artist)
            }
            (Method::Put, "/album/monitor") => {
                let b: Value = serde_json::from_str(body).unwrap();
                let on = b["monitored"].as_bool().unwrap();
                for id in b["albumIds"].as_array().unwrap() {
                    if let Some(a) = st.albums.iter_mut().find(|a| a["id"] == *id) {
                        a["monitored"] = json!(on);
                    }
                }
                (202, json!([]))
            }
            (Method::Post, "/album") => {
                let b: Value = serde_json::from_str(body).unwrap();
                let a = &b["artist"];
                let artist = match st.artists.iter().find(|x| x["foreignArtistId"] == a["foreignArtistId"]).and_then(|x| x["id"].as_i64()) {
                    Some(id) => id,
                    None => {
                        st.next_id += 1;
                        let id = st.next_id;
                        st.artists.push(json!({"id": id, "artistName": a["artistName"], "foreignArtistId": a["foreignArtistId"],
                            "path": format!("{}/{}", a["rootFolderPath"].as_str().unwrap(), a["artistName"].as_str().unwrap()),
                            "monitored": a["monitored"], "monitorNewItems": a["monitorNewItems"], "qualityProfileId": a["qualityProfileId"]}));
                        id
                    }
                };
                st.next_id += 1;
                let id = st.next_id;
                let album = json!({"id": id, "title": b["title"], "foreignAlbumId": b["foreignAlbumId"], "artistId": artist, "monitored": b["monitored"],
                    "duration": 3_153_000, "statistics": {"trackFileCount": 0, "trackCount": 10, "percentOfTracks": 0}});
                st.albums.push(album.clone());
                (201, album)
            }
            (Method::Get, "/release") if st.releases_down => (504, json!({"message": "Gateway timeout"})),
            (Method::Get, "/release") => (200, Value::Array(st.releases.clone())),
            (Method::Post, "/release") if st.refuse_grabs > 0 => {
                st.refuse_grabs -= 1;
                (400, json!({"message": "Download client isn't accepting downloads"}))
            }
            (Method::Post, "/release") => {
                let b: Value = serde_json::from_str(body).unwrap();
                st.grabbed.push(b["guid"].as_str().unwrap_or_default().to_string());
                (200, b)
            }
            (Method::Get, "/trackfile") => (200, Value::Array(st.track_files.clone())),
            (Method::Post, "/command") if st.fail_search => (500, json!({"message": "Internal error"})),
            (Method::Post, "/command") => (201, json!({"id": 1, "name": "AlbumSearch"})),
            (Method::Get, "/command") => {
                let Some(artist) = st.artists.last().and_then(|a| a["id"].as_i64()) else {
                    return (200, json!([]));
                };
                if st.refresh_polls == 0 {
                    return (200, json!([{"name": "RefreshArtist", "status": "completed", "body": {"artistId": artist}}]));
                }
                st.refresh_polls -= 1;
                if st.refresh_polls == 0 {
                    for a in st.albums.iter_mut().filter(|a| a["artistId"] == artist) {
                        a["duration"] = json!(3_153_000);
                        a["monitored"] = json!(false);
                    }
                }
                (200, json!([{"name": "RefreshArtist", "status": "started", "body": {"artistId": artist}}]))
            }
            (Method::Get, "/importlistexclusion") => {
                (200, Value::Array(st.exclusions.iter().map(|id| json!({"foreignId": id, "artistName": "Northlight"})).collect()))
            }
            _ => (405, json!({})),
        }
    }
}

#[async_trait]
impl Web for FakeLidarr {
    async fn send(&self, req: WebRequest) -> AppResult<HttpResponse> {
        let body = match &req.body {
            Body::Json(j) => j.clone(),
            _ => String::new(),
        };
        let u = url::Url::parse(&req.url).unwrap();
        let path = format!("{}{}", u.path(), u.query().map(|q| format!("?{q}")).unwrap_or_default());
        self.log.lock().push((req.method, path, body.clone()));
        if self.st.lock().down {
            return Err(AppError::Network("connection refused".into()));
        }
        assert!(req.headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("x-api-key") && v == "abc123"));
        assert!(!req.url.contains("abc123"));
        let (status, v) = self.handle(req.method, &u, &body);
        Ok(HttpResponse { status, body: Bytes::from(v.to_string()), ..Default::default() })
    }
}

pub(crate) struct Rig {
    pub(super) _dir: tempfile::TempDir,
    pub(crate) db: DbHandle,
    pub(super) web: Arc<FakeLidarr>,
    pub(super) mb: Arc<FakeMb>,
    pub(crate) lidarr: Lidarr,
    /// The clock every Lidarr of this rig reads (starts at 1,800,000,000).
    pub(super) now: Arc<Mutex<i64>>,
    keys: Arc<MemoryStore>,
    /// The Plex this rig's Lidarr asks for scans.
    pub(super) plex: Arc<super::plexside::fake::FakePlex>,
}

impl Rig {
    /// Platter started again: a new Lidarr on the same database, keychain and server.
    pub(super) fn restart(&self) -> Lidarr {
        lidarr_on(&self.db, &self.web, &self.mb, &self.keys, &self.now, &self.plex)
    }
}

impl Rig {
    /// A Platter Bridge beside this rig's desktop: its own database (with
    /// the same library) and device, the same Lidarr, MusicBrainz and
    /// clock, in bridge mode.
    pub(super) fn bridge(&self) -> (tempfile::TempDir, DbHandle, Lidarr) {
        let dir = tempfile::tempdir().unwrap();
        let db = DbHandle::open(dir.path().join("bridge.db")).unwrap();
        let s = crate::settings::Settings { lidarr_url: "http://10.20.30.40:8686".into(), ..Default::default() };
        crate::settings::save(&db, &s).unwrap();
        db.write(|c| {
            c.execute_batch(
                "INSERT INTO albums (id, title, sort_title, artist_id, artist_title, format, subformats, matched) VALUES
                   ('a1', 'First Light', 'First Light', 'ar1', 'Northlight', 'Album', '[]', 1),
                   ('a2', 'Quiet Sketches (Build 2)', 'Quiet Sketches', 'ar1', 'Northlight', NULL, '[]', 0);
                 INSERT INTO album_tags (album_id, version) VALUES ('a2', 'build');",
            )?;
            Ok(())
        })
        .unwrap();
        let keys = Arc::new(MemoryStore::new());
        let n = self.now.clone();
        let lidarr = Lidarr::new(LidarrDeps {
            web: self.web.clone(),
            keys: keys.clone(),
            db: db.clone(),
            plex: Arc::new(Plex(self.web.clone())),
            clock: Arc::new(move || *n.lock()),
            mb: self.mb.clone(),
            artist_mbid: Arc::new(Mbid),
            album_wait: std::time::Duration::ZERO,
            shared: super::shared::Shared::new(crate::sync::SyncStore::new(db.clone(), "bridge-device"), Arc::new(|| "Shed Bridge".to_string())),
            plex_server: Arc::new(super::plexside::fake::FakePlex::default()),
        });
        lidarr.set_bridge_mode(true);
        lidarr.set_key(Some("abc123")).unwrap();
        (dir, db, lidarr)
    }
}

fn lidarr_on(db: &DbHandle, web: &Arc<FakeLidarr>, mb: &Arc<FakeMb>, keys: &Arc<MemoryStore>, now: &Arc<Mutex<i64>>, plex: &Arc<super::plexside::fake::FakePlex>) -> Lidarr {
    let n = now.clone();
    Lidarr::new(LidarrDeps {
        web: web.clone(),
        keys: keys.clone(),
        db: db.clone(),
        plex: Arc::new(Plex(web.clone())),
        clock: Arc::new(move || *n.lock()),
        mb: mb.clone(),
        artist_mbid: Arc::new(Mbid),
        album_wait: std::time::Duration::ZERO,
        shared: super::shared::tests::on(db),
        plex_server: plex.clone(),
    })
}

pub(crate) fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let db = DbHandle::open(dir.path().join("r.db")).unwrap();
    let s = crate::settings::Settings { lidarr_url: "http://10.20.30.40:8686".into(), ..Default::default() };
    crate::settings::save(&db, &s).unwrap();
    db.write(|c| {
        c.execute_batch(
            "INSERT INTO albums (id, title, sort_title, artist_id, artist_title, format, subformats, matched) VALUES
               ('a1', 'First Light', 'First Light', 'ar1', 'Northlight', 'Album', '[]', 1),
               ('a2', 'Quiet Sketches (Build 2)', 'Quiet Sketches', 'ar1', 'Northlight', NULL, '[]', 0);
             INSERT INTO album_tags (album_id, version) VALUES ('a2', 'build');",
        )?;
        Ok(())
    })
    .unwrap();
    let web = FakeLidarr::new();
    let mb = FakeMb::northlight();
    let keys = Arc::new(MemoryStore::new());
    let now = Arc::new(Mutex::new(1_800_000_000));
    let plex = Arc::new(super::plexside::fake::FakePlex::default());
    let lidarr = lidarr_on(&db, &web, &mb, &keys, &now, &plex);
    lidarr.set_key(Some("abc123")).unwrap();
    Rig { _dir: dir, db, web, mb, lidarr, now, keys, plex }
}

pub(super) fn input(rgid: &str, title: &str, typed: Option<&str>) -> RequestInput {
    RequestInput {
        release_group_id: rgid.into(),
        title: title.into(),
        artist: "Northlight".into(),
        artist_id: Some("ar1".into()),
        artist_mbid: None,
        typed: typed.map(str::to_string),
    }
}

/// Every write that reached Lidarr is one of the three allowed, by method and path.
pub(super) fn assert_only_allowed_writes(web: &FakeLidarr) {
    for (m, p, _) in web.log.lock().iter() {
        let ok = match m {
            Method::Get => p.starts_with("/api/v1/"),
            Method::Post => p == "/api/v1/artist" || p == "/api/v1/command",
            Method::Put => p == "/api/v1/album/monitor",
            Method::Delete => super::write::clear_failed_id(p.trim_start_matches("/api/v1")).is_some(),
        };
        assert!(ok, "Lidarr was sent {m:?} {p}");
    }
}

/// Measured on a real Lidarr: searching a new artist's album before its
/// refresh ended rejected every result ("duration is 0"), and the refresh
/// then turned the album's monitoring back off. Platter waits it out.
#[tokio::test]
async fn a_new_artists_album_is_monitored_and_searched_only_after_lidarr_finishes_reading_it() {
    let r = rig();
    r.web.st.lock().refresh_polls = 3;
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    assert_eq!(rec.state, RequestState::Searching, "{:?}", rec.message);
    let log = r.web.log.lock().clone();
    let monitor = log.iter().position(|(m, p, _)| *m == Method::Put && p == "/api/v1/album/monitor").unwrap();
    let search = log.iter().position(|(m, p, _)| *m == Method::Post && p == "/api/v1/command").unwrap();
    let last_refresh_read = log.iter().rposition(|(m, p, _)| *m == Method::Get && p == "/api/v1/command").unwrap();
    assert!(last_refresh_read < monitor && monitor < search, "monitor and search only after the refresh ended");
    let st = r.web.st.lock();
    let album = st.albums.iter().find(|a| a["foreignAlbumId"] == RG_SECOND).unwrap();
    assert_eq!(album["monitored"], true);
    assert!(album["duration"].as_i64().unwrap() > 0);
}

#[tokio::test]
async fn a_refresh_that_never_ends_queues_the_request_instead_of_searching() {
    let r = rig();
    r.web.st.lock().refresh_polls = 10_000;
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    assert_eq!(rec.state, RequestState::Queued);
    assert!(!r.web.writes().iter().any(|(m, p, _)| *m == Method::Post && p == "/api/v1/command"), "no search");
}

#[tokio::test]
async fn a_request_adds_the_artist_limited_then_monitors_and_searches_only_the_album() {
    let r = rig();
    // The very first request needs the album's name typed.
    let e = r.lidarr.request(input(RG_SECOND, "Second Wind", None)).await.unwrap_err();
    assert!(e.to_string().contains("Type the album's name"), "{e}");
    assert!(r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second"))).await.is_err());
    assert!(r.web.writes().is_empty());

    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some(" second  wind "))).await.unwrap();
    assert_eq!(rec.state, RequestState::Searching);
    assert_eq!(rec.destination.as_deref(), Some("/downloads/lidarr/Northlight"));
    assert!(rec.added_artist);
    let writes = r.web.writes();
    let shape: Vec<(Method, &str)> = writes.iter().map(|(m, p, _)| (*m, p.as_str())).collect();
    assert_eq!(shape, vec![(Method::Post, "/api/v1/artist"), (Method::Put, "/api/v1/album/monitor"), (Method::Post, "/api/v1/command")]);
    let add: Value = serde_json::from_str(&writes[0].2).unwrap();
    assert_eq!(add["monitored"], true);
    assert_eq!(add["monitorNewItems"], "none");
    assert_eq!(add["addOptions"], json!({"monitor": "none", "searchForMissingAlbums": false}));
    assert_eq!(add["rootFolderPath"], ROOT);
    assert_eq!((add["qualityProfileId"].as_i64(), add["metadataProfileId"].as_i64()), (Some(2), Some(3)));
    let album_id = rec.lidarr_album_id.unwrap();
    assert_eq!(serde_json::from_str::<Value>(&writes[1].2).unwrap(), json!({"albumIds": [album_id], "monitored": true}));
    assert_eq!(serde_json::from_str::<Value>(&writes[2].2).unwrap(), json!({"name": "AlbumSearch", "albumIds": [album_id]}));
    // Only that album is monitored in Lidarr.
    let on: Vec<String> =
        r.web.st.lock().albums.iter().filter(|a| a["monitored"] == true).map(|a| a["title"].as_str().unwrap().to_string()).collect();
    assert_eq!(on, vec!["Second Wind"]);
    assert_only_allowed_writes(&r.web);

    // The full check ran before the first write (status, root folders...).
    let log = r.web.log.lock().clone();
    let first_write = log.iter().position(|(m, _, _)| *m != Method::Get).unwrap();
    assert!(log[..first_write].iter().any(|(_, p, _)| p == "/api/v1/rootfolder"));
    assert!(log[..first_write].iter().any(|(_, p, _)| p.starts_with("/api/v1/album/lookup?term=lidarr")));

    // Typed once: the next request goes straight through, without adding the artist again.
    let rec = r.lidarr.request(input(RG_EP, "Small Hours", None)).await.unwrap();
    assert_eq!(rec.state, RequestState::Searching);
    assert!(!rec.added_artist);
    assert_eq!(r.web.writes().iter().filter(|(_, p, _)| p == "/api/v1/artist").count(), 1);
    // Asking for the same album again returns the request, sends nothing.
    let before = r.web.writes().len();
    r.lidarr.request(input(RG_EP, "Small Hours", None)).await.unwrap();
    assert_eq!(r.web.writes().len(), before);
    assert_only_allowed_writes(&r.web);
}

#[tokio::test]
async fn read_back_turns_off_anything_else_lidarr_monitored_and_says_so() {
    let r = rig();
    {
        let mut st = r.web.st.lock();
        st.monitor_extra_on_add = true;
        st.new_items_all = true;
    }
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    assert_eq!(rec.state, RequestState::Searching);
    assert!(rec.notes.iter().any(|n| n.contains("Small Hours") && n.contains("turned it off")), "{:?}", rec.notes);
    assert!(rec.notes.iter().any(|n| n.contains("new albums")), "{:?}", rec.notes);
    let writes = r.web.writes();
    let off = writes.iter().position(|(_, p, b)| p == "/api/v1/album/monitor" && b.contains("false")).unwrap();
    let search = writes.iter().position(|(_, p, _)| p == "/api/v1/command").unwrap();
    assert!(off < search, "turned off before searching");
    assert_eq!(r.web.st.lock().albums.iter().filter(|a| a["monitored"] == true).count(), 1);
    assert_only_allowed_writes(&r.web);
}

#[tokio::test]
async fn a_red_check_stops_every_request() {
    let r = rig();
    r.web.st.lock().red = true;
    let e = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap_err();
    assert!(e.to_string().contains("red items"), "{e}");
    assert!(r.web.writes().is_empty());
    assert!(r.lidarr.preview(&input(RG_SECOND, "Second Wind", None)).await.is_err());
    assert!(r.lidarr.requests().is_empty(), "nothing saved");
}

#[tokio::test]
async fn lidarr_metadata_down_or_album_unknown() {
    let r = rig();
    r.web.st.lock().lookup_down = true;
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    assert_eq!((rec.state, rec.message.as_deref()), (RequestState::Queued, Some(super::request::CATALOG_DOWN_NOTE)));
    r.web.st.lock().lookup_down = false;
    r.web.st.lock().lookup_empty = true;
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    assert_eq!((rec.state, rec.message.as_deref()), (RequestState::Queued, Some(super::request::CATALOG_NOTE)));
    assert_eq!(r.lidarr.requests().len(), 1);
    assert!(r.web.writes().is_empty());
}

#[tokio::test]
async fn an_album_already_in_lidarr_shows_its_status_and_is_not_added_again() {
    let r = rig();
    {
        let mut st = r.web.st.lock();
        st.artists.push(json!({"id": 5, "artistName": "Northlight", "foreignArtistId": ARTIST, "path": "/downloads/lidarr/Northlight", "monitored": true}));
        st.albums.push(json!({"id": 9, "title": "Second Wind", "foreignAlbumId": RG_SECOND, "artistId": 5, "monitored": true,
            "statistics": {"trackFileCount": 0, "trackCount": 10, "percentOfTracks": 0}}));
        st.queue.push(json!({"albumId": 9, "status": "downloading", "trackedDownloadState": "downloading"}));
    }
    let p = r.lidarr.preview(&input(RG_SECOND, "Second Wind", None)).await.unwrap();
    assert_eq!(p.existing, Some(RequestState::Downloading));
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    assert!(rec.already_in_lidarr);
    assert_eq!(rec.state, RequestState::Downloading);
    assert!(r.web.writes().is_empty());
}

#[tokio::test]
async fn unofficial_or_clashing_albums_are_refused_before_lidarr_is_asked() {
    let r = rig();
    let e = r.lidarr.request(input(RG_SKETCH, "Quiet Sketches", Some("Quiet Sketches"))).await.unwrap_err();
    assert!(e.to_string().contains("unreleased album already in your library"), "{e}");
    let e = r.lidarr.request(input(RG_BOOT, "Basement Tapes", Some("Basement Tapes"))).await.unwrap_err();
    assert!(e.to_string().contains("bootleg"), "{e}");
    assert!(r.web.log.lock().is_empty(), "Lidarr wasn't contacted");
    assert!(!r.lidarr.typed_confirmed(), "a refused request doesn't count as the first");
}

#[tokio::test]
async fn unreachable_lidarr_queues_and_the_retry_sends_after_a_full_check() {
    let r = rig();
    r.lidarr.check().await.unwrap();
    r.web.st.lock().down = true;
    let p = r.lidarr.preview(&input(RG_SECOND, "Second Wind", None)).await.unwrap();
    assert!(!p.reachable && p.destination_is_guess);
    assert_eq!(p.destination.as_deref(), Some("/downloads/lidarr/Northlight"), "from the last check");
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    assert_eq!(rec.state, RequestState::Queued);
    assert_eq!(rec.message.as_deref(), Some(QUEUED_NOTE));
    assert!(r.web.writes().is_empty());
    // Still down: stays waiting.
    assert_eq!(r.lidarr.retry_queued().await.unwrap(), 0);
    assert_eq!(r.lidarr.requests()[0].state, RequestState::Queued);
    // Back, but now red: still waiting, nothing sent.
    {
        let mut st = r.web.st.lock();
        st.down = false;
        st.red = true;
    }
    r.lidarr.retry_queued().await.unwrap();
    assert_eq!(r.lidarr.requests()[0].state, RequestState::Queued);
    assert!(r.lidarr.requests()[0].message.as_deref().unwrap().contains("red items"));
    assert!(r.web.writes().is_empty());
    // Green: sent.
    r.web.log.lock().clear();
    r.web.st.lock().red = false;
    assert_eq!(r.lidarr.retry_queued().await.unwrap(), 1);
    assert_eq!(r.lidarr.requests()[0].state, RequestState::Searching);
    let log = r.web.log.lock().clone();
    let first_write = log.iter().position(|(m, _, _)| *m != Method::Get).unwrap();
    assert!(log[..first_write].iter().any(|(_, p, _)| p == "/api/v1/system/status"));
    assert!(log[..first_write].iter().any(|(_, p, _)| p == "/api/v1/rootfolder"));
    assert_only_allowed_writes(&r.web);
}

#[tokio::test]
async fn a_new_artists_album_that_appears_late_is_finished_by_the_retry() {
    let r = rig();
    r.web.st.lock().albums_delay = 1_000;
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    assert_eq!(rec.state, RequestState::Queued);
    assert!(rec.message.unwrap().contains("still reading"));
    r.web.st.lock().albums_delay = 0;
    r.lidarr.retry_queued().await.unwrap();
    let rec = &r.lidarr.requests()[0];
    assert_eq!(rec.state, RequestState::Searching);
    assert_eq!(r.web.writes().iter().filter(|(_, p, _)| p == "/api/v1/artist").count(), 1, "the artist is added once");
    assert_only_allowed_writes(&r.web);
}

/// Lidarr lists an artist's new release only after its next refresh of
/// them, and never a single their metadata profile leaves out: for an
/// artist Lidarr has, the album goes in on its own.
#[tokio::test]
async fn a_release_lidarr_doesnt_list_for_an_artist_it_has_goes_in_on_its_own() {
    let r = rig();
    r.web.st.lock().artists.push(json!({"id": 5, "artistName": "Northlight", "foreignArtistId": ARTIST, "path": "/downloads/lidarr/Northlight", "monitored": true}));
    let rec = r.lidarr.request_auto(input(RG_SECOND, "Second Wind", None)).await.unwrap();
    assert_eq!(rec.state, RequestState::Searching, "{:?}", rec.message);
    assert!(!rec.added_artist);
    let writes: Vec<String> = r.web.writes().into_iter().map(|(_, p, _)| p).collect();
    assert!(writes.contains(&"/api/v1/album".to_string()), "{writes:?}");
    assert!(!writes.contains(&"/api/v1/artist".to_string()), "the artist Lidarr has is left as it is");
    let st = r.web.st.lock();
    let monitored: Vec<&str> = st.albums.iter().filter(|a| a["monitored"] == true).filter_map(|a| a["foreignAlbumId"].as_str()).collect();
    assert_eq!(monitored, vec![RG_SECOND], "only that album is marked for download");
}

/// A new artist's single that Lidarr doesn't list once it has read them
/// goes in on its own on the next try.
#[tokio::test]
async fn a_new_artists_release_lidarr_never_lists_goes_in_on_its_own_next_time() {
    let r = rig();
    r.web.st.lock().albums_delay = 1_000;
    let rec = r.lidarr.request_auto(input(RG_SECOND, "Second Wind", None)).await.unwrap();
    assert_eq!(rec.state, RequestState::Queued);
    // Lidarr's list of theirs never shows it (their profile leaves it out).
    {
        let mut st = r.web.st.lock();
        st.albums_delay = 0;
        st.albums.retain(|a| a["foreignAlbumId"] != RG_SECOND);
        // Still reading them: the album isn't added over the refresh.
        st.refresh_polls = 1_000;
    }
    r.lidarr.retry_queued().await.unwrap();
    assert_eq!(r.lidarr.requests()[0].state, RequestState::Queued);
    assert_eq!(r.web.writes().iter().filter(|(_, p, _)| p == "/api/v1/album").count(), 0);
    r.web.st.lock().refresh_polls = 0;
    *r.now.lock() += 3600;
    r.lidarr.retry_queued().await.unwrap();
    let rec = &r.lidarr.requests()[0];
    assert_eq!(rec.state, RequestState::Searching, "{:?}", rec.message);
    assert_eq!(r.web.writes().iter().filter(|(_, p, _)| p == "/api/v1/artist").count(), 1, "the artist is added once");
    assert_eq!(r.web.writes().iter().filter(|(_, p, _)| p == "/api/v1/album").count(), 1);
}

#[tokio::test]
async fn preview_shows_where_files_land() {
    let r = rig();
    let p = r.lidarr.preview(&input(RG_SECOND, "Second Wind", None)).await.unwrap();
    assert!(p.reachable && p.needs_typed && p.adds_artist && !p.destination_is_guess);
    assert_eq!(p.destination.as_deref(), Some("/downloads/lidarr/Northlight"));
    assert_eq!(p.existing, None);
    assert!(r.web.writes().is_empty(), "a preview only reads");
}

#[tokio::test]
async fn a_catalogue_request_uses_the_artist_id_it_names_and_every_guard() {
    let r = rig();
    // From a page for music that isn't in the library: no library id, the
    // MusicBrainz id given, so no name search.
    let named = |rgid: &str, title: &str| RequestInput {
        release_group_id: rgid.into(),
        title: title.into(),
        artist: "Northlight".into(),
        artist_id: None,
        artist_mbid: Some(ARTIST.to_uppercase()),
        typed: None,
    };
    let before = r.mb.count("/artist/?query=");
    let p = r.lidarr.preview(&named(RG_SECOND, "Second Wind")).await.unwrap();
    assert!(p.reachable && p.adds_artist);
    assert_eq!(r.mb.count("/artist/?query="), before, "the named id is used");
    // The guards still run: a bootleg and a title clash with an unreleased build are refused.
    assert!(r.lidarr.preview(&named(RG_BOOT, "Basement Tapes")).await.is_err());
    assert!(r.lidarr.preview(&named(RG_SKETCH, "Quiet Sketches")).await.is_err());
    // Someone else's id: the release isn't theirs alone.
    let mut other = named(RG_SECOND, "Second Wind");
    other.artist_mbid = Some(OTHER.into());
    assert!(r.lidarr.preview(&other).await.is_err());
    assert!(r.web.writes().is_empty());
    // The id goes with a request that waits, for the retry.
    r.web.st.lock().down = true;
    let rec = r.lidarr.request(RequestInput { typed: Some("Second Wind".into()), ..named(RG_SECOND, "Second Wind") }).await.unwrap();
    assert_eq!(rec.state, RequestState::Queued);
    assert_eq!(rec.artist_mbid.as_deref(), Some(ARTIST.to_uppercase().as_str()));
}

#[tokio::test]
async fn status_follows_lidarrs_queue_and_history() {
    let r = rig();
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    let id = rec.lidarr_album_id.unwrap();
    r.web.st.lock().queue.push(json!({"albumId": id, "status": "downloading", "trackedDownloadState": "downloading"}));
    assert_eq!(r.lidarr.refresh_statuses().await.unwrap()[0].state, RequestState::Downloading);
    {
        let mut st = r.web.st.lock();
        st.queue.clear();
        st.history.push(json!({"albumId": id, "eventType": "downloadFailed"}));
    }
    // One bad copy isn't the end of it: another is looked for.
    let l = r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!(l[0].state, RequestState::Searching);
    assert!(l[0].message.as_deref().unwrap().contains("Getting another"), "{:?}", l[0].message);
    r.web.st.lock().albums.clear();
    let l = r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!(l[0].state, RequestState::Failed);
    assert!(l[0].message.is_some());
    assert_only_allowed_writes(&r.web);
}

/// A whole CD in one file: Lidarr downloaded it after the request (the
/// rig's clock starts at 2027-01-15T08:00:00Z) and couldn't import it.
fn one_file_cd(album_id: i64, queue_id: i64) -> Value {
    json!({"id": queue_id, "albumId": album_id, "title": "Northlight-Second_Wind-CD-FLAC-2021-GRP", "status": "completed", "added": "2027-01-15T08:00:30Z",
           "trackedDownloadStatus": "warning", "trackedDownloadState": "importFailed", "downloadId": format!("dl{queue_id}"),
           "statusMessages": [
               {"title": "One or more tracks expected in this release were not imported or missing from the release", "messages": []},
               {"title": "Northlight-Second_Wind-CD-FLAC-2021-GRP.flac", "messages": ["Has missing tracks"]}]})
}

/// Practice mode off (the rig's check starts the first week's practice).
pub(super) fn for_real(r: &Rig) {
    let mut s = crate::settings::load(&r.db);
    s.lidarr_practice_until = 0;
    crate::settings::save(&r.db, &s).unwrap();
}

fn cleared(r: &Rig) -> Vec<String> {
    r.web.writes().into_iter().filter(|(m, _, _)| *m == Method::Delete).map(|(_, p, _)| p).collect()
}

#[tokio::test]
async fn a_download_lidarr_cant_import_is_cleared_blocklisted_and_searched_again() {
    let r = rig();
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    let id = rec.lidarr_album_id.unwrap();
    for_real(&r);
    let searches = |r: &Rig| r.web.writes().iter().filter(|(m, p, b)| *m == Method::Post && p == "/api/v1/command" && b.contains("AlbumSearch")).count();
    let before = searches(&r);
    r.web.st.lock().queue.push(one_file_cd(id, 77));
    let l = r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!(cleared(&r), ["/api/v1/queue/77?removeFromClient=true&blocklist=true&skipRedownload=true"]);
    assert_eq!(searches(&r), before + 1, "and searched for another copy");
    assert_eq!(l[0].state, RequestState::Searching);
    assert_eq!(l[0].message.as_deref(), Some("The copy Lidarr got couldn't be imported (has missing tracks). Platter cleared it and is looking for another."));
    let log = r.lidarr.changes();
    let e = log.iter().find(|c| c.what == "Cleared a download of Second Wind by Northlight that Lidarr couldn't import").unwrap();
    assert_eq!(e.before, "Northlight-Second_Wind-CD-FLAC-2021-GRP: Has missing tracks");
    assert!(!e.asked && !e.practice);
    // The cleared download's failure doesn't count against the request.
    let l = r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!(l[0].state, RequestState::Searching, "{:?}", l[0].message);
    assert_eq!(cleared(&r).len(), 1, "nothing cleared twice");
    assert_only_allowed_writes(&r.web);
}

#[tokio::test]
async fn after_three_bad_copies_platter_stops_and_says_so() {
    let r = rig();
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    let id = rec.lidarr_album_id.unwrap();
    for_real(&r);
    for n in 0..3 {
        r.web.st.lock().queue.push(one_file_cd(id, 70 + n));
        r.lidarr.refresh_statuses().await.unwrap();
    }
    assert_eq!(cleared(&r).len(), 3);
    r.web.st.lock().queue.push(one_file_cd(id, 80));
    let l = r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!(cleared(&r).len(), 3, "the fourth is left");
    assert_eq!(l[0].state, RequestState::Failed);
    assert!(l[0].message.as_deref().unwrap().starts_with("3 copies Lidarr got couldn't be imported"), "{:?}", l[0].message);
}

#[tokio::test]
async fn practice_mode_and_the_setting_off_leave_a_failed_download_alone() {
    let r = rig();
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    let id = rec.lidarr_album_id.unwrap();
    r.web.st.lock().queue.push(one_file_cd(id, 77));
    let mut s = crate::settings::load(&r.db);
    s.lidarr_practice_until = 1_900_000_000;
    crate::settings::save(&r.db, &s).unwrap();
    r.lidarr.refresh_statuses().await.unwrap();
    let l = r.lidarr.refresh_statuses().await.unwrap();
    assert!(cleared(&r).is_empty());
    assert!(l[0].message.as_deref().unwrap().contains("Practice mode"), "{:?}", l[0].message);
    let practice: Vec<String> = r.lidarr.changes().into_iter().filter(|c| c.practice).map(|c| c.what).collect();
    assert_eq!(practice, ["Would clear a download of Second Wind by Northlight that Lidarr couldn't import"], "logged once");
    // Off: Platter only says so.
    s.lidarr_practice_until = 0;
    s.lidarr_clear_failed = false;
    crate::settings::save(&r.db, &s).unwrap();
    let l = r.lidarr.refresh_statuses().await.unwrap();
    assert!(cleared(&r).is_empty());
    assert_eq!(l[0].state, RequestState::Failed);
    assert!(l[0].message.as_deref().unwrap().contains("Clear it on Lidarr's Activity page"), "{:?}", l[0].message);
}

#[tokio::test]
async fn an_album_lidarr_already_had_is_never_cleared() {
    let r = rig();
    r.web.st.lock().albums.push(json!({"id": 9, "artistId": 5, "title": "Second Wind", "foreignAlbumId": RG_SECOND, "monitored": true}));
    r.web.st.lock().artists.push(json!({"id": 5, "artistName": "Northlight", "foreignArtistId": ARTIST, "path": "/downloads/lidarr/Northlight", "monitored": true}));
    r.web.st.lock().queue.push(json!({"albumId": 9, "status": "downloading", "trackedDownloadState": "downloading"}));
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    assert!(rec.already_in_lidarr);
    for_real(&r);
    r.web.st.lock().queue = vec![one_file_cd(9, 77)];
    r.lidarr.refresh_statuses().await.unwrap();
    assert!(cleared(&r).is_empty(), "Lidarr's own download is Lidarr's");
}

#[tokio::test]
async fn a_download_the_user_started_before_the_get_is_never_cleared() {
    let r = rig();
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    for_real(&r);
    let mut cd = one_file_cd(rec.lidarr_album_id.unwrap(), 77);
    cd["added"] = json!("2027-01-15T07:00:00Z");
    r.web.st.lock().queue.push(cd);
    let l = r.lidarr.refresh_statuses().await.unwrap();
    assert!(cleared(&r).is_empty());
    assert_eq!(l[0].state, RequestState::Failed);
    // Nor one Lidarr gives no time or download id for.
    for strip in ["added", "downloadId"] {
        let r = rig();
        let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
        for_real(&r);
        let mut cd = one_file_cd(rec.lidarr_album_id.unwrap(), 77);
        cd.as_object_mut().unwrap().remove(strip);
        r.web.st.lock().queue.push(cd);
        r.lidarr.refresh_statuses().await.unwrap();
        assert!(cleared(&r).is_empty(), "{strip}");
    }
}

#[tokio::test]
async fn a_cleared_download_lidarr_still_lists_isnt_cleared_again_or_failed() {
    let r = rig();
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    for_real(&r);
    let id = rec.lidarr_album_id.unwrap();
    r.web.st.lock().queue.push(one_file_cd(id, 77));
    r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!(cleared(&r).len(), 1);
    // Lidarr lists it again, failed now, before the client lets it go.
    let mut back = one_file_cd(id, 77);
    back["trackedDownloadState"] = json!("failed");
    back["status"] = json!("failed");
    r.web.st.lock().queue.push(back);
    let l = r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!(l[0].state, RequestState::Searching, "{:?}", l[0].message);
    r.web.st.lock().queue[0]["trackedDownloadState"] = json!("importFailed");
    let l = r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!(cleared(&r).len(), 1, "never twice");
    assert_eq!(l[0].cleared.len(), 1);
    assert_eq!(l[0].state, RequestState::Searching);
}

#[tokio::test]
async fn a_clear_that_doesnt_go_out_waits_longer_then_is_left_to_the_user() {
    let r = rig();
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    for_real(&r);
    let id = rec.lidarr_album_id.unwrap();
    r.web.st.lock().queue.push(one_file_cd(id, 77));
    r.web.st.lock().refuse_clear = true;
    let tries = |r: &Rig| r.web.log.lock().iter().filter(|(m, p, _)| *m == Method::Delete && p.starts_with("/api/v1/queue/")).count();
    let l = r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!((tries(&r), l[0].state), (1, RequestState::Importing));
    assert!(l[0].message.as_deref().unwrap().contains("tries again soon"), "{:?}", l[0].message);
    r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!(tries(&r), 1, "not on every look");
    *r.now.lock() += 5 * 60;
    r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!(tries(&r), 2);
    *r.now.lock() += 5 * 60;
    r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!(tries(&r), 2, "ten minutes after the second");
    *r.now.lock() += 5 * 60;
    let l = r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!(tries(&r), 3);
    assert_eq!(l[0].state, RequestState::Failed);
    assert!(l[0].message.as_deref().unwrap().contains("Platter couldn't clear it. Clear it on Lidarr's Activity page."), "{:?}", l[0].message);
}

#[tokio::test]
async fn a_get_that_fails_or_starts_over_is_told() {
    let r = rig();
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    let id = rec.lidarr_album_id.unwrap();
    for_real(&r);
    r.lidarr.take_notices();
    r.web.st.lock().queue.push(one_file_cd(id, 77));
    r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!(
        r.lidarr.take_notices(),
        [("Getting another copy".to_string(), "Second Wind by Northlight. The copy Lidarr got couldn't be imported (has missing tracks). Platter cleared it and is looking for another.".to_string())]
    );
    let mut s = crate::settings::load(&r.db);
    s.lidarr_clear_failed = false;
    crate::settings::save(&r.db, &s).unwrap();
    r.web.st.lock().queue.push(one_file_cd(id, 78));
    // The app's own look (not the follow's) is told too.
    r.lidarr.refresh_statuses().await.unwrap();
    let n = r.lidarr.take_notices();
    assert_eq!(n.len(), 1);
    assert_eq!(n[0].0, "Didn't come through");
    assert!(n[0].1.starts_with("Second Wind by Northlight. Lidarr couldn't import the copy it got (has missing tracks)."), "{}", n[0].1);
    r.lidarr.refresh_statuses().await.unwrap();
    assert!(r.lidarr.take_notices().is_empty(), "told once");
}

#[tokio::test]
async fn only_waiting_or_finished_requests_can_be_cancelled() {
    let r = rig();
    let sent = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    assert!(r.lidarr.cancel(&sent.id).await.is_err());
    r.web.st.lock().down = true;
    let waiting = r.lidarr.request(input(RG_EP, "Small Hours", None)).await.unwrap();
    assert_eq!(waiting.state, RequestState::Queued);
    let left = r.lidarr.cancel(&waiting.id).await.unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, sent.id);
}

#[tokio::test]
async fn missing_releases_need_the_setting_and_a_green_check() {
    let r = rig();
    let every = ["studio", "ep", "live", "compilation"].map(String::from).to_vec();
    crate::settings::save(&r.db, &crate::settings::Settings { get_albums_kinds: every, ..crate::settings::load(&r.db) }).unwrap();
    // No check yet: hidden.
    assert!(!r.lidarr.missing_releases("ar1", "Northlight").await.unwrap().shown);
    assert!(!r.lidarr.status().ready, "Request stays off before a green check");
    r.lidarr.check().await.unwrap();
    assert!(r.lidarr.status().ready);
    let m = r.lidarr.missing_releases("ar1", "Northlight").await.unwrap();
    assert!(m.shown);
    let titles: Vec<&str> = m.items.iter().map(|i| i.title.as_str()).collect();
    // Have First Light; Quiet Sketches clashes with an unreleased build.
    // Singles and live albums show too, each in its section; the live album
    // says why Get can't ask for it.
    assert_eq!(titles, vec!["Tides", "Small Hours", "Second Wind", "Second Wind", "Live at the Harbor"]);
    let sections: Vec<&str> = m.items.iter().map(|i| i.section.as_str()).collect();
    assert_eq!(sections, vec!["albums", "singlesEps", "singlesEps", "albums", "live"]);
    assert_eq!(m.items[3].year, Some(2021));
    assert_eq!(m.items[1].kind, "ep");
    assert_eq!(m.items[2].kind, "single");
    assert!(m.items[..4].iter().all(|i| i.refusal.is_none()));
    assert!(m.items[4].refusal.as_deref().is_some_and(|r| r.contains("live")), "{:?}", m.items[4].refusal);
    assert_eq!(m.items[4].secondary, ["live"]);
    // Each has its small cover from the Cover Art Archive, fetched through the art cache.
    assert_eq!(
        m.items[3].thumb.as_deref(),
        Some(format!("/ext/https://coverartarchive.org/release-group/{RG_SECOND}/front-250").as_str())
    );
    assert!(m.items.iter().all(|i| crate::artistinfo::art::ext_url(i.thumb.as_deref().unwrap()).is_some()));
    assert_eq!(super::request::cover_thumb("not an id"), None);
    r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    let m = r.lidarr.missing_releases("ar1", "Northlight").await.unwrap();
    assert_eq!(m.items[3].request, Some(RequestState::Searching));
    // The Get albums kinds narrow them.
    let s = crate::settings::Settings { get_albums_kinds: vec!["studio".into()], ..crate::settings::load(&r.db) };
    crate::settings::save(&r.db, &s).unwrap();
    let m = r.lidarr.missing_releases("ar1", "Northlight").await.unwrap();
    assert_eq!(m.items.iter().map(|i| i.section.as_str()).collect::<Vec<_>>(), ["albums", "albums"]);
    // Setting off: hidden.
    let s = crate::settings::Settings { show_missing_releases: false, ..crate::settings::load(&r.db) };
    crate::settings::save(&r.db, &s).unwrap();
    assert!(!r.lidarr.missing_releases("ar1", "Northlight").await.unwrap().shown);
    // A red check later hides them too.
    let s = crate::settings::Settings { show_missing_releases: true, ..crate::settings::load(&r.db) };
    crate::settings::save(&r.db, &s).unwrap();
    r.web.st.lock().red = true;
    r.lidarr.check().await.unwrap();
    assert!(!r.lidarr.missing_releases("ar1", "Northlight").await.unwrap().shown);
    assert!(!r.lidarr.status().ready, "a red check turns Request off again");
    assert!(r.mb.count("/release?artist=") >= 1);
}

#[tokio::test]
async fn auto_requests_run_every_guard_and_the_full_check_without_a_typed_name() {
    let r = rig();
    let rec = r.lidarr.request_auto(input(RG_SECOND, "Second Wind", None)).await.unwrap();
    assert!(rec.auto);
    assert_eq!(rec.state, RequestState::Searching);
    let log = r.web.log.lock().clone();
    let first_write = log.iter().position(|(m, _, _)| *m != Method::Get).unwrap();
    assert!(log[..first_write].iter().any(|(_, p, _)| p == "/api/v1/rootfolder"), "the full check ran first");
    assert_only_allowed_writes(&r.web);
    assert!(!r.lidarr.typed_confirmed(), "an automatic request doesn't stand in for the first typed one");
    // Never asked for twice.
    let before = r.web.writes().len();
    let again = r.lidarr.request_auto(input(RG_SECOND, "Second Wind", None)).await.unwrap();
    assert_eq!(again.id, rec.id);
    assert_eq!(r.web.writes().len(), before);
}

#[tokio::test]
async fn refused_auto_requests_are_kept_with_why_and_lidarr_is_not_asked() {
    let r = rig();
    let clash = r.lidarr.request_auto(input(RG_SKETCH, "Quiet Sketches", None)).await.unwrap();
    assert_eq!(clash.state, RequestState::Failed);
    assert!(clash.message.as_deref().unwrap().contains("unreleased album already in your library"));
    let boot = r.lidarr.request_auto(input(RG_BOOT, "Basement Tapes", None)).await.unwrap();
    assert_eq!(boot.state, RequestState::Failed);
    assert!(boot.message.as_deref().unwrap().contains("bootleg"));
    assert!(r.web.log.lock().is_empty(), "Lidarr wasn't contacted");
    let list = r.lidarr.requests();
    assert_eq!(list.len(), 2);
    assert!(list.iter().all(|x| x.auto && x.state == RequestState::Failed));
    // A refused one isn't tried again.
    assert_eq!(r.lidarr.request_auto(input(RG_BOOT, "Basement Tapes", None)).await.unwrap().id, boot.id);
}

#[tokio::test]
async fn a_red_check_or_no_lidarr_keeps_an_auto_request_waiting() {
    let r = rig();
    r.web.st.lock().red = true;
    let rec = r.lidarr.request_auto(input(RG_SECOND, "Second Wind", None)).await.unwrap();
    assert_eq!(rec.state, RequestState::Queued);
    assert!(rec.message.as_deref().unwrap().contains("red items"));
    assert!(r.web.writes().is_empty());
    r.web.st.lock().down = true;
    let rec = r.lidarr.request_auto(input(RG_EP, "Small Hours", None)).await.unwrap();
    assert_eq!(rec.state, RequestState::Queued);
    {
        let mut st = r.web.st.lock();
        st.down = false;
        st.red = false;
    }
    r.lidarr.retry_queued().await.unwrap();
    assert!(r.lidarr.requests().iter().all(|x| x.state == RequestState::Searching));
    assert_only_allowed_writes(&r.web);
}

#[tokio::test]
async fn an_auto_request_waits_for_lidarrs_catalog_to_list_a_new_release() {
    use super::request::{CATALOG_NOTE, CATALOG_WAIT};
    let r = rig();
    r.web.st.lock().lookup_empty = true;
    let rec = r.lidarr.request_auto(input(RG_SECOND, "Second Wind", None)).await.unwrap();
    assert_eq!(rec.state, RequestState::Queued, "waits instead of failing");
    assert_eq!(rec.message.as_deref(), Some(CATALOG_NOTE));
    let start = *r.now.lock();
    assert_eq!(rec.wait_until, Some(start + CATALOG_WAIT));
    assert!(r.web.writes().is_empty());
    // Not tried again before its time, even by the five-minute retry.
    r.web.st.lock().lookup_empty = false;
    let looks = r.web.log.lock().len();
    *r.now.lock() += CATALOG_WAIT - 60;
    assert_eq!(r.lidarr.retry_queued().await.unwrap(), 0);
    assert_eq!(r.web.log.lock().len(), looks, "Lidarr wasn't asked");
    // The catalog caught up: it goes the usual way.
    *r.now.lock() += 120;
    assert_eq!(r.lidarr.retry_queued().await.unwrap(), 1);
    let now = r.lidarr.requests().into_iter().find(|x| x.id == rec.id).unwrap();
    assert_eq!(now.state, RequestState::Searching);
    assert_eq!(now.wait_until, None);
    assert_only_allowed_writes(&r.web);
}

#[tokio::test]
async fn an_auto_request_waits_out_lidarrs_metadata_service_being_down_without_using_up_its_tries() {
    use super::request::{CATALOG_WAIT, MAX_ATTEMPTS};
    let r = rig();
    r.web.st.lock().lookup_down = true;
    let rec = r.lidarr.request_auto(input(RG_SECOND, "Second Wind", None)).await.unwrap();
    assert_eq!(rec.state, RequestState::Queued);
    for _ in 0..MAX_ATTEMPTS + 2 {
        *r.now.lock() += CATALOG_WAIT;
        r.lidarr.retry_queued().await.unwrap();
    }
    let now = r.lidarr.requests().into_iter().find(|x| x.id == rec.id).unwrap();
    assert_eq!(now.state, RequestState::Queued, "still waiting after more tries than a passing error gets");
    assert_eq!(now.attempts, 0);
}

#[tokio::test]
async fn asking_by_hand_for_a_release_waiting_on_the_catalog_tries_it_now() {
    let r = rig();
    r.web.st.lock().lookup_empty = true;
    let rec = r.lidarr.request_auto(input(RG_SECOND, "Second Wind", None)).await.unwrap();
    assert!(rec.wait_until.is_some());
    // Still not listed: it says why, and goes back to waiting.
    let still = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    assert_eq!(still.message.as_deref(), Some(super::request::CATALOG_NOTE));
    let list = r.lidarr.requests();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].state, RequestState::Queued);
    assert!(list[0].wait_until.is_some());
    // Listed now: sent at once, the same request.
    r.web.st.lock().lookup_empty = false;
    let sent = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    assert_eq!(sent.id, rec.id);
    assert_eq!(sent.state, RequestState::Searching);
    assert_eq!(r.lidarr.requests().len(), 1);
    assert_only_allowed_writes(&r.web);
}

#[tokio::test]
async fn an_auto_request_the_catalog_never_lists_fails_after_a_month() {
    use super::request::{CATALOG_GIVE_UP, CATALOG_WAIT, CATALOG_WAIT_LATER};
    let r = rig();
    r.web.st.lock().lookup_empty = true;
    let rec = r.lidarr.request_auto(input(RG_SECOND, "Second Wind", None)).await.unwrap();
    *r.now.lock() += CATALOG_GIVE_UP - CATALOG_WAIT;
    r.lidarr.retry_queued().await.unwrap();
    assert_eq!(r.lidarr.requests()[0].state, RequestState::Queued);
    *r.now.lock() += CATALOG_WAIT_LATER;
    r.lidarr.retry_queued().await.unwrap();
    let now = r.lidarr.requests().into_iter().find(|x| x.id == rec.id).unwrap();
    assert_eq!(now.state, RequestState::Failed);
    assert!(now.message.as_deref().unwrap().contains("a month"), "{:?}", now.message);
    assert!(r.web.writes().is_empty());
}

#[tokio::test]
async fn a_get_by_hand_waits_for_lidarrs_catalog_too() {
    use super::request::{CATALOG_NOTE, CATALOG_SOON, CATALOG_WAIT, CATALOG_WAIT_LATER};
    let r = rig();
    r.web.st.lock().lookup_empty = true;
    let got = r.lidarr.get(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    assert!(got.needs.is_none(), "nothing for the user to do");
    let rec = got.record.unwrap();
    assert_eq!((rec.state, rec.message.as_deref()), (RequestState::Queued, Some(CATALOG_NOTE)));
    // While it isn't listed, a try is one look at the catalog, not the whole check.
    *r.now.lock() += CATALOG_WAIT;
    let before = r.web.log.lock().len();
    r.lidarr.retry_queued().await.unwrap();
    let asked: Vec<String> = r.web.log.lock()[before..].iter().map(|(_, p, _)| p.split('?').next().unwrap().to_string()).collect();
    assert!(asked.iter().any(|p| p == "/api/v1/album/lookup") && !asked.iter().any(|p| p == "/api/v1/rootfolder"), "{asked:?}");
    // Every hour at first, less often after a couple of days.
    *r.now.lock() += CATALOG_SOON;
    r.lidarr.retry_queued().await.unwrap();
    assert_eq!(r.lidarr.requests()[0].wait_until, Some(*r.now.lock() + CATALOG_WAIT_LATER));
    r.web.st.lock().lookup_empty = false;
    *r.now.lock() += CATALOG_WAIT_LATER;
    assert_eq!(r.lidarr.retry_queued().await.unwrap(), 1);
    assert_eq!(r.lidarr.requests()[0].state, RequestState::Searching);
    // It took a while, so it's told when it's here.
    r.lidarr.take_notices();
    let id = r.lidarr.requests()[0].lidarr_album_id.unwrap();
    r.web.st.lock().albums.iter_mut().find(|a| a["id"] == id).unwrap()["statistics"] = json!({"trackFileCount": 10, "trackCount": 10, "percentOfTracks": 100.0});
    r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!(r.lidarr.take_notices(), [("It's here".to_string(), "Second Wind by Northlight is on your server now.".to_string())]);
}

/// A request that went out, and its album's id in Lidarr.
async fn sent(r: &Rig) -> i64 {
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    r.lidarr.take_notices();
    rec.lidarr_album_id.unwrap()
}

fn broke(album: i64, n: i64) -> Value {
    json!({"id": n, "albumId": album, "downloadId": format!("bad{n}"), "eventType": "downloadFailed", "date": crate::jellyfin::types::iso(1_800_000_000 + 60 * n),
        "data": {"message": "Aborted, cannot be completed - https://example.org/not-complete"}})
}

fn album_searches(r: &Rig) -> usize {
    r.web.writes().iter().filter(|(m, p, b)| *m == Method::Post && p == "/api/v1/command" && b.contains("AlbumSearch")).count()
}

#[tokio::test]
async fn a_broken_download_is_followed_by_another_copy() {
    let r = rig();
    let id = sent(&r).await;
    r.web.st.lock().history = vec![broke(id, 1)];
    let l = r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!(l[0].state, RequestState::Searching);
    assert_eq!(l[0].message.as_deref(), Some("That copy was broken (Aborted, cannot be completed). Getting another."));
    assert_eq!(r.lidarr.take_notices()[0].0, "Getting another copy");
    assert_eq!(album_searches(&r), 1, "Lidarr looks for another itself first");
    // It didn't: Platter asks, once.
    *r.now.lock() += super::recover::LIDARR_FIRST_S;
    r.lidarr.refresh_statuses().await.unwrap();
    r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!(album_searches(&r), 2);
    assert_eq!(r.lidarr.requests()[0].bad, ["bad1"]);
    assert!(r.lidarr.take_notices().is_empty(), "told once");
    assert!(cleared(&r).is_empty(), "nothing is deleted");
    assert_only_allowed_writes(&r.web);
}

#[tokio::test]
async fn three_broken_copies_in_a_row_end_it_and_getting_it_again_starts_over() {
    let r = rig();
    let id = sent(&r).await;
    for n in 1..=3 {
        *r.now.lock() += 60;
        r.web.st.lock().history.insert(0, broke(id, n));
        r.lidarr.refresh_statuses().await.unwrap();
    }
    let l = r.lidarr.requests();
    assert_eq!(l[0].state, RequestState::Failed);
    assert_eq!(l[0].message.as_deref(), Some("3 copies in a row came down broken (Aborted, cannot be completed). Get it again to try once more."));
    // Again, later: the old failures don't count, and it's searched for.
    *r.now.lock() += 3600;
    let searched = album_searches(&r);
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", None)).await.unwrap();
    assert_eq!((rec.state, rec.already_in_lidarr, rec.had), (RequestState::Searching, false, false), "{:?}", rec.message);
    assert_eq!(album_searches(&r), searched + 1);
    let l = r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!(l[0].state, RequestState::Searching, "{:?}", l[0].message);
}

#[tokio::test]
async fn a_failed_download_still_in_the_queue_counts_once() {
    let r = rig();
    let id = sent(&r).await;
    r.web.st.lock().queue.push(json!({"id": 4, "albumId": id, "downloadId": "bad1", "status": "failed", "trackedDownloadState": "downloadFailedPending", "errorMessage": "Unpacking failed"}));
    r.lidarr.refresh_statuses().await.unwrap();
    r.lidarr.refresh_statuses().await.unwrap();
    {
        let mut st = r.web.st.lock();
        st.queue.clear();
        st.history = vec![broke(id, 1)];
    }
    let l = r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!((l[0].state, l[0].bad.len()), (RequestState::Searching, 1));
}

#[tokio::test]
async fn a_download_waiting_for_a_hand_import_is_said_and_never_cleared() {
    let r = rig();
    let id = sent(&r).await;
    for_real(&r);
    let mut cd = one_file_cd(id, 77);
    cd["trackedDownloadState"] = json!("importBlocked");
    r.web.st.lock().queue.push(cd);
    let l = r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!((l[0].state, l[0].message.as_deref()), (RequestState::Importing, None), "it may still sort itself out");
    for wait in [super::recover::BLOCKED_AFTER_S, 86_400] {
        *r.now.lock() += wait;
        let l = r.lidarr.refresh_statuses().await.unwrap();
        assert_eq!(l[0].state, RequestState::Importing);
        assert_eq!(l[0].message.as_deref(), Some("It's downloaded, but Lidarr isn't sure about this copy (Has missing tracks). Add it on Lidarr's Activity page, or get another, which deletes this one."));
        assert_eq!(l[0].blocked.as_deref(), Some("dl77"), "the button is offered for it");
        assert!(cleared(&r).is_empty());
    }
}

/// A request whose download waits for a hand import, with the button on it.
async fn blocked(r: &Rig) -> (String, i64) {
    let id = sent(r).await;
    for_real(r);
    let mut cd = one_file_cd(id, 77);
    cd["trackedDownloadState"] = json!("importBlocked");
    r.web.st.lock().queue.push(cd);
    r.lidarr.refresh_statuses().await.unwrap();
    *r.now.lock() += super::recover::BLOCKED_AFTER_S;
    let l = r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!(l[0].blocked.as_deref(), Some("dl77"));
    (l[0].id.clone(), id)
}

#[tokio::test]
async fn get_another_copy_deletes_that_one_download_and_looks_again() {
    let r = rig();
    let (req, _) = blocked(&r).await;
    // Something else of the user's in the queue stays there.
    r.web.st.lock().queue.push(json!({"id": 5, "albumId": 4242, "downloadId": "theirs", "status": "completed", "trackedDownloadState": "importBlocked"}));
    let before = album_searches(&r);
    let rec = r.lidarr.another_copy(&req, "dl77").await.unwrap();
    assert_eq!(cleared(&r), ["/api/v1/queue/77?removeFromClient=true&blocklist=true&skipRedownload=true"]);
    assert_eq!((rec.state, rec.blocked.as_deref()), (RequestState::Searching, None), "{:?}", rec.message);
    assert_eq!(album_searches(&r), before + 1);
    let log = r.lidarr.changes();
    let e = log.iter().find(|c| c.what == "Deleted a download of Second Wind by Northlight that Lidarr wanted added by hand").unwrap();
    assert!(e.asked && !e.practice);
    assert_eq!(e.before, "Northlight-Second_Wind-CD-FLAC-2021-GRP: Has missing tracks");
    // The deleted copy's failure in Lidarr's history doesn't count, and a second tap does nothing.
    assert_eq!(r.lidarr.refresh_statuses().await.unwrap()[0].state, RequestState::Searching);
    assert!(r.lidarr.another_copy(&req, "dl77").await.is_err());
    assert_eq!(cleared(&r).len(), 1);
    assert_only_allowed_writes(&r.web);
}

#[tokio::test]
async fn get_another_copy_leaves_anything_else_alone() {
    // Another download than the one shown.
    let r = rig();
    let (req, id) = blocked(&r).await;
    assert!(r.lidarr.another_copy(&req, "dl78").await.is_err());
    // Lidarr is adding it after all.
    r.web.st.lock().queue[0]["trackedDownloadState"] = json!("importing");
    assert_eq!(r.lidarr.another_copy(&req, "dl77").await.unwrap_err().message(), super::another::MOVED_ON);
    // The same download holds an album of theirs too.
    {
        let mut st = r.web.st.lock();
        st.queue[0]["trackedDownloadState"] = json!("importBlocked");
        st.queue.push(json!({"id": 78, "albumId": id + 1000, "downloadId": "dl77", "status": "completed", "trackedDownloadState": "importBlocked"}));
    }
    assert_eq!(r.lidarr.another_copy(&req, "dl77").await.unwrap_err().message(), super::another::SHARED);
    r.web.st.lock().queue.pop();
    // A queue too long to read whole.
    r.web.st.lock().queue_total = 900;
    assert!(r.lidarr.another_copy(&req, "dl77").await.is_err());
    r.web.st.lock().queue_total = 0;
    // Practice mode writes down what it would do.
    let mut s = crate::settings::load(&r.db);
    s.lidarr_practice_until = i64::MAX;
    crate::settings::save(&r.db, &s).unwrap();
    assert_eq!(r.lidarr.another_copy(&req, "dl77").await.unwrap_err().message(), super::another::PRACTICE);
    assert!(r.lidarr.changes().iter().any(|c| c.practice && c.what.starts_with("Would delete a download of Second Wind")));
    for_real(&r);
    // The download client doesn't answer: nothing changed, and the button is still there.
    r.web.st.lock().refuse_clear = true;
    assert!(r.lidarr.another_copy(&req, "dl77").await.is_err());
    assert_eq!(r.lidarr.requests()[0].blocked.as_deref(), Some("dl77"));
    assert_eq!(r.web.st.lock().queue.len(), 1, "it's all still there");
}

#[tokio::test]
async fn another_copy_leaves_albums_marked_since_alone() {
    // Platter added the artist for Second Wind; Small Hours was asked for after.
    let r = rig();
    let (req, _) = blocked(&r).await;
    let ep = r.lidarr.request(input(RG_EP, "Small Hours", None)).await.unwrap();
    assert_eq!(ep.state, RequestState::Searching);
    let rec = r.lidarr.another_copy(&req, "dl77").await.unwrap();
    assert_eq!(rec.state, RequestState::Searching, "{:?}", rec.message);
    let on: Vec<String> =
        r.web.st.lock().albums.iter().filter(|a| a["monitored"] == true).map(|a| a["title"].as_str().unwrap().to_string()).collect();
    assert!(on.contains(&"Small Hours".to_string()) && on.contains(&"Second Wind".to_string()), "{on:?}");
    assert!(!r.web.writes().iter().any(|(_, p, b)| p == "/api/v1/album/monitor" && b.contains("false")), "nothing turned off");
}

#[tokio::test]
async fn a_send_retried_after_an_error_still_checks_the_artists_marks() {
    let r = rig();
    blocked(&r).await;
    let mut rec = r.lidarr.request(input(RG_EP, "Small Hours", None)).await.unwrap();
    rec.added_artist = true;
    rec.lidarr_album_id = None;
    assert!(super::request::fresh_artist(&rec), "first send");
    rec.lidarr_album_id = Some(7);
    assert!(super::request::fresh_artist(&rec), "marked, then the search failed: the retry still checks");
    rec.dropped.push("dl77".into());
    assert!(!super::request::fresh_artist(&rec), "another copy: albums marked since stay");
    rec.added_artist = false;
    rec.dropped.clear();
    assert!(!super::request::fresh_artist(&rec), "an artist already there is never touched");
}

#[tokio::test]
async fn a_blocked_download_from_before_the_request_has_no_button() {
    let r = rig();
    let id = sent(&r).await;
    for_real(&r);
    let mut cd = one_file_cd(id, 77);
    cd["trackedDownloadState"] = json!("importBlocked");
    cd["added"] = json!("2027-01-10T08:00:00Z");
    r.web.st.lock().queue.push(cd);
    r.lidarr.refresh_statuses().await.unwrap();
    *r.now.lock() += super::recover::BLOCKED_AFTER_S;
    let l = r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!(l[0].blocked, None);
    assert!(l[0].message.as_deref().unwrap().contains("wants someone to add it by hand"), "{:?}", l[0].message);
}

#[tokio::test]
async fn an_import_that_doesnt_happen_says_why_and_is_never_cleared() {
    let r = rig();
    let id = sent(&r).await;
    for_real(&r);
    r.web.st.lock().queue.push(json!({"id": 4, "albumId": id, "downloadId": "d1", "status": "completed", "added": "2027-01-15T08:00:30Z",
        "trackedDownloadStatus": "warning", "trackedDownloadState": "importPending", "statusMessages": [{"title": "x", "messages": ["No files found are eligible for import in /downloads/x"]}]}));
    let l = r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!((l[0].state, l[0].message.as_deref()), (RequestState::Importing, None));
    *r.now.lock() += super::recover::STUCK_AFTER_S;
    let l = r.lidarr.refresh_statuses().await.unwrap();
    let m = l[0].message.clone().unwrap();
    assert!(m.contains("can't add it yet (No files found are eligible for import in /downloads/x)"), "{m}");
    let told = r.lidarr.take_notices();
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].0, "Not added yet");
    r.lidarr.refresh_statuses().await.unwrap();
    assert!(r.lidarr.take_notices().is_empty(), "told once");
    assert!(cleared(&r).is_empty());
}

#[tokio::test]
async fn a_download_that_vanishes_ends_plainly_instead_of_downloading_forever() {
    let r = rig();
    let id = sent(&r).await;
    r.web.st.lock().history = vec![json!({"id": 1, "albumId": id, "downloadId": "d1", "eventType": "grabbed", "date": "2027-01-15T08:00:10Z"})];
    let l = r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!(l[0].state, RequestState::Downloading);
    *r.now.lock() += super::recover::GONE_AFTER_S;
    let l = r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!((l[0].state, l[0].message.as_deref()), (RequestState::Failed, Some(super::recover::GONE_NOTE)));
    // Taken out of Lidarr by hand: said at once.
    let r = rig();
    let id = sent(&r).await;
    r.web.st.lock().history = vec![json!({"id": 1, "albumId": id, "downloadId": "d1", "eventType": "downloadIgnored", "date": "2027-01-15T08:00:10Z"})];
    let l = r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!((l[0].state, l[0].message.as_deref()), (RequestState::Failed, Some(super::recover::REMOVED_NOTE)));
}

#[tokio::test]
async fn an_album_that_isnt_out_yet_is_searched_for_on_its_day() {
    let r = rig();
    // The rig's clock starts on 2027-01-15.
    r.web.st.lock().comes_out = Some("2027-01-22T00:00:00Z".into());
    let rec = r.lidarr.request_auto(input(RG_SECOND, "Second Wind", None)).await.unwrap();
    assert_eq!((rec.state, rec.message.as_deref()), (RequestState::Searching, Some("Comes out January 22. Platter gets it then.")));
    assert_eq!(album_searches(&r), 0);
    r.lidarr.check().await.unwrap();
    *r.now.lock() += 5 * 24 * 3600;
    r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!(album_searches(&r), 0);
    *r.now.lock() += 2 * 24 * 3600;
    let l = r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!(album_searches(&r), 1);
    assert_eq!((l[0].message.as_deref(), l[0].comes_out), (None, None));
    assert_eq!(l[0].next_search_at, Some(*r.now.lock() + 3600), "and again on the usual schedule from there");
}

#[tokio::test]
async fn auto_requests_an_older_build_failed_for_the_catalog_wait_again() {
    use super::request::{CATALOG_GIVE_UP, CATALOG_NOTE, NOT_IN_CATALOG};
    let r = rig();
    let now = *r.now.lock();
    let failed = |id: &str, rgid: &str, auto: bool, msg: &str, age: i64| {
        let mut rec = r.lidarr.new_record(&input(rgid, "Second Wind", None), rgid.into(), auto);
        rec.id = id.into();
        rec.state = RequestState::Failed;
        rec.message = Some(msg.into());
        rec.created_at = now - age;
        rec
    };
    let metadata = format!("Platter tried 12 times and gave up. The last try said: {} Get it again to try once more.", super::api::METADATA_DOWN);
    let list = vec![
        failed("lag", RG_SECOND, true, NOT_IN_CATALOG, 3 * 24 * 3600),
        failed("down", RG_EP, true, &metadata, 24 * 3600),
        failed("old", "10000000-0000-0000-0000-000000000001", true, NOT_IN_CATALOG, CATALOG_GIVE_UP + 60),
        failed("hand", "20000000-0000-0000-0000-000000000002", false, NOT_IN_CATALOG, 3600),
        failed("bootleg", RG_BOOT, true, "Only a bootleg or promo release exists.", 3600),
    ];
    r.lidarr.save_records(&list).unwrap();
    let woke = r.lidarr.wake_catalog_waits().await.unwrap();
    let mut ids: Vec<&str> = woke.iter().map(|w| w.id.as_str()).collect();
    ids.sort();
    assert_eq!(ids, ["down", "lag"]);
    let after = r.lidarr.requests();
    for x in &after {
        let waits = x.id == "lag" || x.id == "down";
        assert_eq!(x.state == RequestState::Queued, waits, "{}", x.id);
        if waits {
            assert_eq!(x.message.as_deref(), Some(CATALOG_NOTE));
            assert_eq!(x.attempts, 0);
        }
    }
    assert!(r.lidarr.wake_catalog_waits().await.unwrap().is_empty(), "once");
    // They go on the next retry.
    r.lidarr.retry_queued().await.unwrap();
    let after = r.lidarr.requests();
    assert!(after.iter().filter(|x| x.id == "lag" || x.id == "down").all(|x| x.state == RequestState::Searching));
    assert_only_allowed_writes(&r.web);
}

#[tokio::test]
async fn picking_for_a_song_uses_musicbrainz_only() {
    let r = rig();
    let p = r.lidarr.pick("Northlight", Some("ar1"), "Breathe In", true, None).await.unwrap();
    assert_eq!(p.group.unwrap().id, RG_SECOND);
    assert!(r.web.log.lock().is_empty());
}

// ------------------------------------------------------------------ modes

fn protect(r: &Rig) {
    use super::modes::{ArtistPrefs, ModeSetting};
    r.lidarr.save_prefs(ARTIST, &ArtistPrefs { mode: ModeSetting::Protected, ..Default::default() }).unwrap();
    let s = crate::settings::Settings { lidarr_staging_folder: STAGING.into(), ..crate::settings::load(&r.db) };
    crate::settings::save(&r.db, &s).unwrap();
}

#[tokio::test]
async fn a_new_artist_never_lands_in_a_staging_folder_with_the_lowest_id() {
    // Lidarr's staging folder has id 2 and the library folder id 3, and
    // Platter wasn't told which one is staging.
    let r = rig();
    r.web.st.lock().staging_first = true;
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    assert_eq!(rec.state, RequestState::Searching, "{:?}", rec.message);
    let writes = r.web.writes();
    let add: Value = serde_json::from_str(&writes[0].2).unwrap();
    assert_eq!(add["rootFolderPath"], "/data/media/music/Lidarr", "the folder Plex scans");
    assert_eq!(rec.destination.as_deref(), Some("/data/media/music/Lidarr/Northlight"));
    assert_only_allowed_writes(&r.web);
}

#[tokio::test]
async fn a_protected_artist_is_added_unmonitored_into_staging_only() {
    let r = rig();
    r.web.st.lock().staging = true;
    protect(&r);
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    assert_eq!(rec.state, RequestState::Searching, "{:?}", rec.message);
    assert!(rec.protected);
    assert_eq!(rec.destination.as_deref(), Some("/data/staging/music/Northlight"));
    let writes = r.web.writes();
    let add: Value = serde_json::from_str(&writes[0].2).unwrap();
    assert_eq!(add["monitored"], false);
    assert_eq!(add["rootFolderPath"], STAGING);
    assert_eq!(add["addOptions"], json!({"monitor": "none", "searchForMissingAlbums": false}));
    // Then only the requested album is monitored, and only it is searched.
    let shape: Vec<(Method, &str)> = writes.iter().map(|(m, p, _)| (*m, p.as_str())).collect();
    assert_eq!(shape, vec![(Method::Post, "/api/v1/artist"), (Method::Put, "/api/v1/album/monitor"), (Method::Post, "/api/v1/command")]);
    // Lidarr's path was read back after the add.
    assert!(r.web.log.lock().iter().any(|(m, p, _)| *m == Method::Get && p.starts_with("/api/v1/artist/")));
    assert_only_allowed_writes(&r.web);
}

#[tokio::test]
async fn protected_requests_wait_for_a_staging_folder_while_managed_ones_go_ahead() {
    let r = rig();
    use super::modes::{ArtistPrefs, ModeSetting};
    r.lidarr.save_prefs(ARTIST, &ArtistPrefs { mode: ModeSetting::Protected, ..Default::default() }).unwrap();
    let e = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap_err().to_string();
    assert!(e.contains("No staging folder for protected artists"), "{e}");
    assert!(r.web.writes().is_empty());
    // The same Lidarr, the artist Managed: sent to the library root.
    r.lidarr.save_prefs(ARTIST, &ArtistPrefs { mode: ModeSetting::Managed, ..Default::default() }).unwrap();
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    assert_eq!(rec.state, RequestState::Searching);
    assert!(!rec.protected);
    assert_eq!(rec.destination.as_deref(), Some("/downloads/lidarr/Northlight"));
}

#[tokio::test]
async fn the_exclusion_check_blocks_every_add() {
    for protected in [false, true] {
        let r = rig();
        r.web.st.lock().staging = true;
        protect(&r);
        if !protected {
            use super::modes::{ArtistPrefs, ModeSetting};
            r.lidarr.save_prefs(ARTIST, &ArtistPrefs { mode: ModeSetting::Managed, ..Default::default() }).unwrap();
        }
        r.web.st.lock().exclusions = vec![ARTIST.to_uppercase()];
        let e = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap_err().to_string();
        assert!(e.contains("import list exclusions"), "{e}");
        assert!(r.web.writes().is_empty(), "nothing sent (protected: {protected})");
        let auto = r.lidarr.request_auto(input(RG_EP, "Small Hours", None)).await.unwrap();
        assert_eq!(auto.state, RequestState::Failed);
        assert!(r.web.writes().is_empty());
    }
}

#[tokio::test]
async fn an_album_plex_matched_to_the_release_group_is_never_requested() {
    let r = rig();
    r.db.write(|c| {
        c.execute("UPDATE albums SET mbid = ?1 WHERE id = 'a1'", [RG_SECOND])?;
        Ok(())
    })
    .unwrap();
    let e = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap_err().to_string();
    assert!(e.contains("already in your library"), "{e}");
    assert!(r.web.writes().is_empty());
}

#[tokio::test]
async fn request_these_takes_at_most_ten_and_runs_each_request_on_its_own() {
    let r = rig();
    // Eleven albums: refused before Lidarr or MusicBrainz is asked anything.
    let many: Vec<RequestInput> = (0..11).map(|i| input(&format!("20000000-0000-0000-0000-0000000000{i:02}"), "X", None)).collect();
    let e = r.lidarr.request_batch(many).await.unwrap_err();
    assert!(e.message().contains("up to 10"), "{e}");
    assert!(r.web.log.lock().is_empty());
    assert!(r.lidarr.request_batch(vec![]).await.is_err());
    // The same album twice counts once; ten different ones are fine.
    let ten: Vec<RequestInput> = (0..10).map(|i| input(&format!("20000000-0000-0000-0000-0000000000{i:02}"), "X", None)).collect();
    assert_eq!(super::request::batch_inputs(ten).unwrap().len(), 10);
    let twice = vec![input(RG_SECOND, "Second Wind", None), input(&RG_SECOND.to_uppercase(), "Second Wind", None)];
    assert_eq!(super::request::batch_inputs(twice).unwrap().len(), 1);
    // Still one request at a time: the first ever needs the name typed, so
    // without it nothing is written and each says why.
    let out = r.lidarr.request_batch(vec![input(RG_SECOND, "Second Wind", None), input(RG_EP, "Small Hours", None)]).await.unwrap();
    assert_eq!(out.len(), 2);
    assert!(out.iter().all(|i| i.record.is_none() && i.error.as_deref().is_some_and(|m| m.contains("Type the album's name"))));
    assert!(r.web.writes().is_empty());
    // After one typed request, a batch sends each, with every guard.
    r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    let out = r.lidarr.request_batch(vec![input(RG_EP, "Small Hours", None), input(RG_BOOT, "Bootleg", None)]).await.unwrap();
    assert_eq!(out[0].record.as_ref().map(|x| x.state), Some(RequestState::Searching));
    assert!(out[1].record.is_none() && out[1].error.is_some(), "the bootleg is refused, the rest still went");
    assert_only_allowed_writes(&r.web);
    let saved = r.db.read(|c| Ok(super::request::saved_requests(c))).unwrap();
    assert_eq!(saved.len(), 2);
}

/// Lidarr can move an album to another edition at any moment (its daily
/// refresh with "Automatically Switch Release" on). The request reads the
/// edition before monitoring and again before searching, and stops when it
/// changed in between.
#[tokio::test]
async fn a_request_stops_before_searching_when_lidarr_switches_the_edition() {
    let r = rig();
    // The first read (before monitoring) sees the 10-track edition; later ones the 14-track one.
    r.web.st.lock().switch_after = Some(1);
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    assert_eq!(rec.state, RequestState::Failed, "{:?}", rec.message);
    let m = rec.message.unwrap();
    assert!(m.contains("Lidarr moved Second Wind to the 14-track edition") && m.contains("didn't search"), "{m}");
    assert!(!r.web.writes().iter().any(|(m, p, _)| *m == Method::Post && p == "/api/v1/command"), "no search was sent");
    let seen = r.lidarr.changes().into_iter().find(|c| c.by_lidarr).expect("logged");
    assert_eq!(seen.what, "Lidarr switched Second Wind to the 14-track edition");
    assert_only_allowed_writes(&r.web);
}

#[tokio::test]
async fn requests_a_bridge_made_are_taken_once_and_never_come_back_after_clearing() {
    let bridge = rig();
    let device = rig();
    let sent = bridge.lidarr.request_auto(input(RG_SECOND, "Second Wind", None)).await.unwrap();
    assert_eq!(sent.state, RequestState::Searching);
    let done = super::request::RequestRecord { id: "bridge-2".into(), release_group_id: RG_SKETCH.to_ascii_uppercase(), state: RequestState::Imported, ..sent.clone() };
    let waiting = super::request::RequestRecord { id: "bridge-3".into(), release_group_id: RG_EP.into(), state: RequestState::Queued, ..sent.clone() };
    let refused = super::request::RequestRecord { id: "bridge-4".into(), release_group_id: RG_BOOT.into(), state: RequestState::Failed, ..sent.clone() };
    let odd = super::request::RequestRecord { id: "bridge-5".into(), release_group_id: "not an id".into(), ..sent.clone() };
    let all = vec![sent.clone(), done.clone(), waiting, refused, odd];
    assert_eq!(device.lidarr.adopt_requests(all.clone()).await.unwrap(), 2, "only what Lidarr has, with a real id");
    let list = device.lidarr.requests();
    assert_eq!(list.len(), 2);
    assert!(list.iter().all(|r| r.auto));
    assert!(list.iter().any(|r| r.release_group_id == RG_SKETCH), "ids are kept the way the device keeps them");
    // The same again: nothing new.
    assert_eq!(device.lidarr.adopt_requests(all.clone()).await.unwrap(), 0);
    // Cleared on the device: it doesn't come back.
    device.lidarr.cancel(&done.id).await.unwrap();
    assert_eq!(device.lidarr.requests().len(), 1);
    assert_eq!(device.lidarr.adopt_requests(all).await.unwrap(), 0);
    assert_eq!(device.lidarr.requests().len(), 1);
    // One the device asked for itself isn't taken over.
    let own = device.lidarr.request_auto(input(RG_EP, "Small Hours", None)).await.unwrap();
    let theirs = super::request::RequestRecord { id: "bridge-6".into(), release_group_id: RG_EP.into(), state: RequestState::Searching, ..sent };
    assert_eq!(device.lidarr.adopt_requests(vec![theirs]).await.unwrap(), 0);
    assert_eq!(device.lidarr.requests().iter().filter(|r| r.release_group_id == RG_EP).map(|r| r.id.clone()).collect::<Vec<_>>(), vec![own.id]);
}

#[test]
fn the_daily_count_for_follows_adds_up_every_devices_own() {
    use crate::radar::RadarLidarr;
    let r = rig();
    let day = 20_000;
    r.lidarr.shared().put("follow:day|phone", &json!({"day": day, "n": 2})).unwrap();
    r.lidarr.shared().put("follow:day|bridge", &json!({"day": day - 1, "n": 9})).unwrap();
    assert_eq!(r.lidarr.asked_on(day), 2, "yesterday's doesn't count");
    r.lidarr.note_asked(day);
    r.lidarr.note_asked(day);
    assert_eq!(r.lidarr.asked_on(day), 4);
    assert_eq!(r.lidarr.shared().get::<Value>("follow:day|phone").unwrap()["n"], 2, "another device's count is never written here");
    r.lidarr.note_asked(day + 1);
    assert_eq!(r.lidarr.asked_on(day + 1), 1, "a new day starts at one");
}

#[tokio::test]
async fn a_fresh_phone_with_only_the_bridge_gets_music_with_nothing_set_up_on_it() {
    use super::api::{DirectRoute, LidarrRoute, Route};
    let r = rig();
    r.web.st.lock().staging = true;
    // Signed in to Plex and nothing else: no Lidarr address, key or staging folder here.
    r.lidarr.set_key(None).unwrap();
    crate::settings::save(&r.db, &crate::settings::Settings { lidarr_url: String::new(), ..crate::settings::load(&r.db) }).unwrap();
    let web = r.web.clone();
    r.lidarr.set_bridge_route(Some(Arc::new(move || {
        let key = crate::plex::token::Token::new("abc123").unwrap();
        DirectRoute::new(web.clone(), "http://10.20.30.40:8686", key, vec![], Route::Bridge).ok().map(|d| Arc::new(d) as Arc<dyn LidarrRoute>)
    })));
    r.lidarr.set_home_staging(Arc::new(|| Some(STAGING.to_string())));
    assert_eq!(r.lidarr.staging_folder(), STAGING, "the Bridge's staging folder counts here");
    let st = r.lidarr.status();
    assert!(st.home_side && !st.ready && !st.check_failed);
    // The check that runs by itself passes through the Bridge, with no staging finding.
    let checked = r.lidarr.check().await.unwrap();
    assert!(checked.passed, "{:?}", checked.findings.iter().filter(|f| f.level == super::check::Level::Red).map(|f| &f.id).collect::<Vec<_>>());
    assert!(r.lidarr.status().ready, "Get shows");
    // A protected artist lands in the Bridge's staging folder.
    use super::modes::{ArtistPrefs, ModeSetting};
    r.lidarr.save_prefs(ARTIST, &ArtistPrefs { mode: ModeSetting::Protected, ..Default::default() }).unwrap();
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", Some("Second Wind"))).await.unwrap();
    assert_eq!(rec.destination.as_deref(), Some("/data/staging/music/Northlight"), "{:?}", rec.message);

    // A Bridge with no staging folder: protected artists wait, the rest still get Get.
    r.lidarr.set_home_staging(Arc::new(|| None));
    let checked = r.lidarr.check().await.unwrap();
    assert!(!checked.passed && checked.managed_ok);
    assert!(r.lidarr.status().ready && !r.lidarr.status().check_failed);
}
