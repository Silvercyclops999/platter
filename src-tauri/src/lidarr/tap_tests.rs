//! Tapping a song the library doesn't have, against the faked Lidarr,
//! MusicBrainz and Plex of the request tests, with a fake download client
//! (the queue) and a host that records what it was asked to play. Nothing
//! real is reached.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};

use super::mbpick::tests::RG_SECOND;
use super::quick::{CLIENT_NOTE, NO_COPY, SLOW_NOTE};
use super::request::{CATALOG_NOTE, CATALOG_WAIT};
use super::request_tests::{FakeLidarr, Rig, for_real, rig};
use super::tap::{
    AWAY_NOTE, LATE_EVERY, LibraryTrack, PLAYS_WITHIN, PLEX_GAVE_UP_NOTE, PLEX_GIVE_UP, PLEX_LATE_NOTE, PLEX_WAIT, STALLED_AFTER, STALLED_NOTE, TAP_RETRY_EVERY, Tap, TapHost, TapInput,
    TapPhase, Taps, WAITING_EVERY,
};
use crate::error::AppResult;
use crate::web::Method;

#[derive(Default)]
struct Host {
    files: Mutex<Vec<PathBuf>>,
    library: Mutex<Vec<(String, bool)>>,
    refreshed: Mutex<usize>,
    flagged: Mutex<Vec<String>>,
    found: Mutex<Vec<String>>,
    seen: Mutex<Vec<(TapPhase, Option<u8>)>>,
}

#[async_trait]
impl TapHost for Host {
    fn changed(&self, tap: &Tap) {
        self.seen.lock().push((tap.phase, tap.progress));
    }
    async fn play_file(&self, _tap: &Tap, file: &Path) -> AppResult<()> {
        self.files.lock().push(file.to_path_buf());
        Ok(())
    }
    async fn play_library(&self, _tap: &Tap, track: &LibraryTrack, from_download: bool) -> AppResult<bool> {
        self.library.lock().push((track.track_id.clone(), from_download));
        Ok(true)
    }
    fn refresh_library(&self) {
        *self.refreshed.lock() += 1;
    }
    fn flag_missing(&self, tap: &Tap) {
        self.flagged.lock().push(tap.title.clone());
    }
    fn found(&self, tap: &Tap) {
        self.found.lock().push(tap.title.clone());
    }
}

struct T {
    r: Rig,
    host: Arc<Host>,
    taps: Taps,
    dl: tempfile::TempDir,
}

/// A readable, silent audio file this long (a WAV at a tiny rate).
pub(super) fn silence(secs: u32) -> Vec<u8> {
    const RATE: u32 = 200;
    let n = secs * RATE;
    let mut b = b"RIFF".to_vec();
    b.extend((36 + n).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(16u32.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend(RATE.to_le_bytes());
    b.extend(RATE.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend(8u16.to_le_bytes());
    b.extend(b"data");
    b.extend(n.to_le_bytes());
    b.resize(b.len() + n as usize, 128);
    b
}

fn release(guid: &str, protocol: &str, seeders: Option<i64>) -> Value {
    json!({"guid": guid, "indexerId": 3, "title": format!("Northlight - Second Wind {guid}"), "protocol": protocol, "seeders": seeders,
        "quality": {"quality": {"id": 6, "name": "FLAC"}}, "approved": true, "rejected": false, "rejections": [], "downloadAllowed": true})
}

/// A rig whose first request ever was confirmed already, with two copies
/// on the indexers (a thin torrent first, usenet second).
async fn setup() -> T {
    let r = rig();
    // The first request ever was typed once, some time ago; Lidarr doesn't have the artist yet.
    r.db.write(|c| crate::db::store::kv_set(c, "lidarr.typedConfirmed", "1")).unwrap();
    r.web.st.lock().releases = vec![release("t-1", "torrent", Some(2)), release("nzb-1", "usenet", None)];
    let host = Arc::new(Host::default());
    let taps = Taps::new(r.lidarr.clone(), host.clone());
    T { r, host, taps, dl: tempfile::tempdir().unwrap() }
}

fn tap_in() -> TapInput {
    TapInput {
        title: "Dawn".into(),
        artist: "Northlight".into(),
        artist_id: Some("ar1".into()),
        album: Some("Second Wind".into()),
        release_group_id: Some(RG_SECOND.into()),
        duration_ms: Some(201_000),
        ..Default::default()
    }
}

fn album_id(web: &FakeLidarr) -> i64 {
    web.st.lock().albums.iter().find(|a| a["foreignAlbumId"] == RG_SECOND).and_then(|a| a["id"].as_i64()).unwrap()
}

fn writes(web: &FakeLidarr) -> Vec<(Method, String)> {
    web.writes().into_iter().map(|(m, p, _)| (m, p)).collect()
}

fn count(web: &FakeLidarr, method: Method, path: &str) -> usize {
    web.log.lock().iter().filter(|(m, p, _)| *m == method && p.split('?').next() == Some(path)).count()
}

impl T {
    /// The download is in the client's queue, this far along.
    fn downloading(&self, left: f64) {
        let id = album_id(&self.r.web);
        self.r.web.st.lock().queue = vec![json!({"albumId": id, "status": "downloading", "trackedDownloadState": "downloading", "size": 100.0, "sizeleft": left,
            "protocol": "usenet", "outputPath": self.dl.path().join("Second Wind").to_string_lossy()})];
    }

    /// The download finished: its files are in the client's folder, Lidarr hasn't imported yet.
    fn finished(&self) {
        let dir = self.dl.path().join("Second Wind");
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["01 - Rise.flac", "02 - Dawn.flac"] {
            std::fs::write(dir.join(f), silence(201)).unwrap();
        }
        let id = album_id(&self.r.web);
        self.r.web.st.lock().queue = vec![json!({"albumId": id, "status": "completed", "trackedDownloadState": "importPending", "size": 100.0, "sizeleft": 0.0,
            "protocol": "usenet", "outputPath": dir.to_string_lossy()})];
    }

    /// Lidarr imported it into the artist's folder.
    fn imported(&self) {
        let id = album_id(&self.r.web);
        let mut st = self.r.web.st.lock();
        st.queue.clear();
        st.history = vec![json!({"albumId": id, "eventType": "downloadImported"})];
        if let Some(a) = st.albums.iter_mut().find(|a| a["id"] == id) {
            a["statistics"] = json!({"trackFileCount": 10, "trackCount": 10, "percentOfTracks": 100.0});
        }
        st.track_files = vec![
            json!({"id": 1, "path": "/downloads/lidarr/Northlight/Second Wind (2024)/01 - Rise.flac", "albumId": id}),
            json!({"id": 2, "path": "/downloads/lidarr/Northlight/Second Wind (2024)/02 - Dawn.flac", "albumId": id}),
        ];
    }

    /// Plex scanned it and the library caught up.
    fn in_library(&self) {
        self.r
            .db
            .write(|c| {
                c.execute_batch(&format!(
                    "INSERT INTO albums (id, title, sort_title, artist_id, artist_title, mbid, added_at) VALUES ('a9', 'Second Wind', 'Second Wind', 'ar1', 'Northlight', '{RG_SECOND}', 2);
                     INSERT INTO tracks (id, title, album_id, album_title, artist_id, artist_title, track_number, part_key) VALUES
                       ('t91', 'Rise', 'a9', 'Second Wind', 'ar1', 'Northlight', 1, '/library/parts/91/1/file.flac'),
                       ('t92', 'Dawn', 'a9', 'Second Wind', 'ar1', 'Northlight', 2, '/library/parts/92/1/file.flac');"
                ))?;
                Ok(())
            })
            .unwrap();
    }

    /// Lidarr downloaded a whole CD in one file at `added` and couldn't import it.
    fn import_failed(&self, added: &str) {
        let id = album_id(&self.r.web);
        self.r.web.st.lock().queue = vec![json!({"id": 77, "albumId": id, "title": "Northlight-Second_Wind-CD-FLAC-2021-GRP", "status": "completed",
            "trackedDownloadStatus": "warning", "trackedDownloadState": "importFailed", "downloadId": "dl77", "added": added, "protocol": "usenet",
            "statusMessages": [{"title": "Northlight-Second_Wind-CD-FLAC-2021-GRP.flac", "messages": ["Has missing tracks"]}]})];
    }

    fn tap0(&self) -> Tap {
        self.taps.list().into_iter().next().unwrap()
    }
}

/// The timing test: the fastest copy is grabbed straight away (no waiting
/// for Lidarr to read the artist), the song starts as soon as its file is
/// complete, before the import and the scan, then moves to Plex's copy.
#[tokio::test]
async fn a_tapped_song_plays_from_the_finished_download_before_the_import_and_the_scan() {
    let t = setup().await;
    let before = 0;
    let out = t.taps.tap(tap_in()).await.unwrap();
    let tap = out.tap.expect("sent");
    assert_eq!(tap.phase, TapPhase::Downloading, "{:?}", tap.message);
    assert!(tap.timings.found_ms.is_some());
    // Only the album went in, the usenet copy was grabbed, nothing asked Lidarr to search.
    let new: Vec<(Method, String)> = writes(&t.r.web)[before..].to_vec();
    assert_eq!(
        new,
        vec![(Method::Post, "/api/v1/album".into()), (Method::Put, "/api/v1/album/monitor".into()), (Method::Post, "/api/v1/release".into())]
    );
    assert_eq!(t.r.web.st.lock().grabbed, ["nzb-1"]);
    assert_eq!(count(&t.r.web, Method::Get, "/api/v1/release"), 1, "one search of the indexers");
    let add: Value = serde_json::from_str(&t.r.web.writes()[before].2).unwrap();
    assert_eq!(add["addOptions"]["searchForNewAlbum"], false);
    assert_eq!(add["artist"]["addOptions"], json!({"monitor": "none", "searchForMissingAlbums": false}));

    t.downloading(38.0);
    t.taps.follow().await;
    assert_eq!((t.tap0().phase, t.tap0().progress), (TapPhase::Downloading, Some(62)));
    assert!(t.host.files.lock().is_empty());

    t.finished();
    t.taps.follow().await;
    let tap = t.tap0();
    assert_eq!(tap.phase, TapPhase::Playing);
    assert!(tap.from_download);
    assert_eq!(t.host.files.lock().as_slice(), [t.dl.path().join("Second Wind").join("02 - Dawn.flac")]);
    assert!(t.r.plex.scans.lock().is_empty(), "playing before the import and the scan");
    assert!(tap.timings.downloaded_ms.is_some() && tap.timings.playing_ms.is_some());

    t.imported();
    t.taps.follow().await;
    assert_eq!(t.r.plex.scans.lock().as_slice(), ["/downloads/lidarr/Northlight/Second Wind (2024)"], "just that folder");
    assert!(*t.host.refreshed.lock() >= 1);
    assert_eq!(t.tap0().phase, TapPhase::Playing, "still playing from the download");

    t.in_library();
    t.taps.follow().await;
    assert_eq!(t.host.library.lock().as_slice(), [("t92".to_string(), true)], "moved to Plex's copy (at the same spot, the host's job)");
    assert_eq!(t.tap0().phase, TapPhase::Ready);
    let last = t.r.lidarr.last_get().unwrap();
    assert_eq!(last.title, "Dawn");
    assert!(last.timings.found_ms.is_some() && last.timings.downloaded_ms.is_some() && last.timings.playing_ms.is_some());
    // Done: no more reads of Lidarr for it.
    let reads = t.r.web.log.lock().len();
    t.taps.follow().await;
    assert_eq!(t.r.web.log.lock().len(), reads);
}

#[tokio::test]
async fn without_the_file_in_reach_it_plays_the_moment_the_library_has_it() {
    let t = setup().await;
    t.taps.tap(tap_in()).await.unwrap();
    // The client's folder isn't reachable from this device.
    let id = album_id(&t.r.web);
    t.r.web.st.lock().queue = vec![json!({"albumId": id, "status": "completed", "trackedDownloadState": "importPending", "sizeleft": 0.0, "outputPath": "/nowhere/Second Wind"})];
    t.taps.follow().await;
    assert_eq!(t.tap0().phase, TapPhase::Importing);
    assert!(t.host.files.lock().is_empty());
    t.imported();
    t.in_library();
    t.taps.follow().await;
    assert_eq!(t.host.library.lock().as_slice(), [("t92".to_string(), false)]);
    assert_eq!(t.tap0().phase, TapPhase::Ready);
}

#[tokio::test]
async fn play_while_arriving_off_waits_for_the_library() {
    let t = setup().await;
    let mut s = crate::settings::load(&t.r.db);
    s.lidarr_play_arriving = false;
    crate::settings::save(&t.r.db, &s).unwrap();
    t.taps.tap(tap_in()).await.unwrap();
    t.finished();
    t.taps.follow().await;
    assert!(t.host.files.lock().is_empty());
    assert_eq!(t.tap0().phase, TapPhase::Importing);
}

#[tokio::test]
async fn nothing_on_the_indexers_says_so_once_and_keeps_it_on_the_list() {
    let t = setup().await;
    t.r.web.st.lock().releases.clear();
    let tap = t.taps.tap(tap_in()).await.unwrap().tap.unwrap();
    assert_eq!(tap.phase, TapPhase::Waiting);
    assert_eq!(tap.message.as_deref(), Some(NO_COPY));
    assert!(t.r.web.st.lock().grabbed.is_empty());
    let rec = t.r.lidarr.requests().into_iter().find(|r| r.release_group_id == RG_SECOND).expect("stays on the list");
    assert!(rec.next_search_at.is_some(), "searched again on the usual schedule");
    t.taps.follow().await;
    t.taps.follow().await;
    assert_eq!(count(&t.r.web, Method::Get, "/api/v1/release"), 1, "no searching in the background beyond the schedule");
    assert_eq!(t.tap0().phase, TapPhase::Waiting);
}

#[tokio::test]
async fn copies_that_are_incomplete_or_unofficial_are_turned_down_with_why() {
    let t = setup().await;
    t.r.web.st.lock().releases = vec![
        json!({"guid": "a", "indexerId": 3, "protocol": "usenet", "approved": false, "rejected": true, "rejections": ["Album match is not close enough: 61.2% vs 80%"]}),
        json!({"guid": "b", "indexerId": 3, "protocol": "torrent", "approved": true, "seeders": 0}),
    ];
    let tap = t.taps.tap(tap_in()).await.unwrap().tap.unwrap();
    assert_eq!(tap.phase, TapPhase::Waiting);
    let m = tap.message.unwrap();
    assert!(m.contains("turned down") && m.contains("not close enough") && m.contains(NO_COPY), "{m}");
    assert!(t.r.web.st.lock().grabbed.is_empty());
}

#[tokio::test]
async fn a_download_client_that_refuses_every_copy_is_tried_again_soon() {
    let t = setup().await;
    t.r.web.st.lock().refuse_grabs = 99;
    let tap = t.taps.tap(tap_in()).await.unwrap().tap.unwrap();
    assert_eq!(tap.phase, TapPhase::Waiting);
    let m = tap.message.unwrap();
    assert!(m.contains(CLIENT_NOTE) && m.contains("isn't accepting downloads") && m.contains("tries again in a few minutes"), "{m}");
    assert_eq!(count(&t.r.web, Method::Post, "/api/v1/release"), 2, "both copies were offered");
    assert!(t.r.web.st.lock().grabbed.is_empty());
    // A few minutes later Lidarr is asked again, by itself.
    t.r.lidarr.check().await.unwrap();
    *t.r.now.lock() += 5 * 60;
    t.r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!(count(&t.r.web, Method::Post, "/api/v1/command"), 1);
}

#[tokio::test]
async fn a_copy_the_download_client_refuses_is_followed_by_the_next_one() {
    let t = setup().await;
    t.r.web.st.lock().refuse_grabs = 1;
    let tap = t.taps.tap(tap_in()).await.unwrap().tap.unwrap();
    assert_eq!(tap.phase, TapPhase::Downloading);
    assert_eq!(t.r.web.st.lock().grabbed, ["t-1"], "the second best");
}

#[tokio::test]
async fn indexers_that_never_answer_leave_the_search_to_lidarr() {
    let t = setup().await;
    t.r.web.st.lock().releases_down = true;
    let tap = t.taps.tap(tap_in()).await.unwrap().tap.unwrap();
    assert_eq!(tap.phase, TapPhase::Searching);
    assert_eq!(tap.message.as_deref(), Some(SLOW_NOTE));
    assert_eq!(count(&t.r.web, Method::Post, "/api/v1/command"), 1, "Lidarr's own search");
    // Lidarr finds one: the tap carries on.
    t.downloading(50.0);
    t.taps.follow().await;
    assert_eq!((t.tap0().phase, t.tap0().progress), (TapPhase::Downloading, Some(50)));
}

#[tokio::test]
async fn a_second_tap_on_the_same_song_while_its_coming_joins_the_first() {
    let t = setup().await;
    let a = t.taps.tap(tap_in()).await.unwrap().tap.unwrap();
    let b = t.taps.tap(tap_in()).await.unwrap().tap.unwrap();
    assert_eq!(a.id, b.id);
    assert_eq!(t.r.web.st.lock().grabbed.len(), 1, "no second grab");
    assert_eq!(count(&t.r.web, Method::Get, "/api/v1/release"), 1);
    assert_eq!(t.taps.list().len(), 1);
}

#[tokio::test]
async fn only_the_latest_tap_plays_when_it_lands() {
    let t = setup().await;
    t.taps.tap(tap_in()).await.unwrap();
    // Another song tapped since (already in the library here): the first one
    // still comes in, but doesn't take over.
    t.taps.list();
    {
        let other = TapInput { title: "Rise".into(), ..tap_in() };
        t.taps.tap(other).await.unwrap();
    }
    let first = t.taps.list().into_iter().find(|x| x.title == "Dawn").unwrap();
    assert!(!first.wanted);
    t.finished();
    t.taps.follow().await;
    let files = t.host.files.lock().clone();
    assert_eq!(files, [t.dl.path().join("Second Wind").join("01 - Rise.flac")], "only the newest tap plays");
}

#[tokio::test]
async fn a_tap_that_needs_you_leaves_the_last_one_playing_when_it_lands() {
    let t = setup().await;
    t.taps.tap(tap_in()).await.unwrap();
    // A song MusicBrainz doesn't know: refused, nothing sent.
    let other = TapInput { title: "Nowhere".into(), release_group_id: Some("00000000-0000-4000-8000-000000000000".into()), album: Some("Nowhere".into()), ..tap_in() };
    let out = t.taps.tap(other).await.unwrap();
    assert!(out.tap.is_none());
    assert_eq!(out.needs.map(|n| n.kind).as_deref(), Some("refused"));
    assert!(t.tap0().wanted, "the last tap still plays when it lands");
    t.finished();
    t.taps.follow().await;
    assert_eq!(t.host.files.lock().as_slice(), [t.dl.path().join("Second Wind").join("02 - Dawn.flac")]);
}

#[tokio::test]
async fn a_tap_meanwhile_stops_an_older_one_playing_mid_look() {
    let t = setup().await;
    t.taps.tap(tap_in()).await.unwrap();
    // A look starts with Dawn still the latest...
    let looked = t.tap0();
    assert!(looked.wanted);
    // ...and another song is tapped before it gets to playing.
    t.taps.tap(TapInput { title: "Rise".into(), ..tap_in() }).await.unwrap();
    t.finished();
    let after = t.taps.step(looked).await;
    assert!(t.host.files.lock().is_empty(), "Dawn doesn't take over from the newer tap");
    assert_ne!(after.phase, TapPhase::Playing);
}

#[tokio::test]
async fn tapping_a_song_that_landed_since_plays_it_from_the_library() {
    let t = setup().await;
    t.taps.tap(tap_in()).await.unwrap();
    t.imported();
    t.in_library();
    t.taps.follow().await;
    assert_eq!(t.tap0().phase, TapPhase::Ready);
    assert_eq!(t.host.library.lock().len(), 1);
    let again = t.taps.tap(tap_in()).await.unwrap().tap.unwrap();
    assert_eq!(again.phase, TapPhase::Ready);
    assert_eq!(t.host.library.lock().as_slice(), [("t92".to_string(), false), ("t92".to_string(), false)], "plays again");
    assert_eq!(t.taps.list().len(), 1, "the same tap, not a second one");
    assert_eq!(t.r.web.st.lock().grabbed.len(), 1, "no second grab");
}

#[tokio::test(start_paused = true)]
async fn a_stalled_download_is_shown_and_followed_on() {
    let t = setup().await;
    t.taps.tap(tap_in()).await.unwrap();
    t.downloading(60.0);
    t.taps.follow().await;
    assert_eq!(t.tap0().message, None);
    tokio::time::advance(STALLED_AFTER + Duration::from_secs(1)).await;
    t.taps.follow().await;
    assert_eq!(t.tap0().message.as_deref(), Some(STALLED_NOTE));
    assert_eq!(t.tap0().phase, TapPhase::Downloading, "keeps trying");
    t.downloading(20.0);
    t.taps.follow().await;
    assert_eq!(t.tap0().message, None, "moving again");
    assert_eq!(t.tap0().progress, Some(80));
}

#[tokio::test(start_paused = true)]
async fn plex_never_finding_it_keeps_the_download_playing_and_flags_it() {
    let t = setup().await;
    t.taps.tap(tap_in()).await.unwrap();
    t.finished();
    t.taps.follow().await;
    t.imported();
    t.taps.follow().await;
    tokio::time::advance(PLEX_WAIT + Duration::from_secs(1)).await;
    t.taps.follow().await;
    let tap = t.tap0();
    assert_eq!(tap.phase, TapPhase::Playing);
    assert!(tap.from_download);
    assert_eq!(tap.message.as_deref(), Some(PLEX_LATE_NOTE));
    assert_eq!(t.host.flagged.lock().as_slice(), ["Dawn"]);
    // Flagged: looked at once a minute from now on, not every couple of seconds.
    let reads = t.r.web.log.lock().len();
    t.taps.follow().await;
    assert_eq!(t.r.web.log.lock().len(), reads, "not looked at again yet");
    tokio::time::advance(LATE_EVERY).await;
    t.taps.follow().await;
    assert!(t.r.web.log.lock().len() > reads);
    assert_eq!(t.host.flagged.lock().len(), 1, "flagged once");
    assert!(t.host.found.lock().is_empty());
    // Plex shows it after all: the flag clears.
    t.in_library();
    tokio::time::advance(LATE_EVERY).await;
    t.taps.follow().await;
    assert_eq!(t.host.found.lock().as_slice(), ["Dawn"]);
}

#[tokio::test(start_paused = true)]
async fn a_tap_plex_never_shows_stops_being_followed() {
    let t = setup().await;
    t.taps.tap(tap_in()).await.unwrap();
    t.finished();
    t.taps.follow().await;
    t.imported();
    t.taps.follow().await;
    tokio::time::advance(PLEX_WAIT + Duration::from_secs(1)).await;
    t.taps.follow().await;
    assert_eq!(t.host.flagged.lock().as_slice(), ["Dawn"]);
    tokio::time::advance(PLEX_GIVE_UP).await;
    t.taps.follow().await;
    let tap = t.tap0();
    assert_eq!(tap.phase, TapPhase::Failed);
    assert_eq!(tap.message.as_deref(), Some(PLEX_GAVE_UP_NOTE));
    assert!(!tap.wanted, "it lets go of the player");
    assert!(!tap.from_download);
    let reads = t.r.web.log.lock().len();
    for _ in 0..3 {
        tokio::time::advance(LATE_EVERY).await;
        t.taps.follow().await;
    }
    assert_eq!(t.r.web.log.lock().len(), reads, "no more looks at Lidarr");
    assert_eq!(t.host.flagged.lock().len(), 1, "Library doctor still lists it");
}

#[tokio::test(start_paused = true)]
async fn lidarr_out_of_reach_keeps_the_tap_waiting_and_says_so() {
    let t = setup().await;
    t.r.web.st.lock().down = true;
    let tap = t.taps.tap(tap_in()).await.unwrap().tap.unwrap();
    assert_eq!(tap.phase, TapPhase::Searching);
    assert_eq!(tap.message.as_deref(), Some(AWAY_NOTE));
    t.taps.follow().await;
    assert_eq!(t.tap0().message.as_deref(), Some(AWAY_NOTE));
    // Back: the waiting request isn't sent again on every look, only every so often.
    t.r.web.st.lock().down = false;
    t.taps.follow().await;
    t.taps.follow().await;
    assert!(t.r.web.writes().is_empty(), "not sent again every couple of seconds");
    tokio::time::advance(TAP_RETRY_EVERY).await;
    t.taps.follow().await;
    // It goes out the quick way, as the tap did: only the album, the fastest copy grabbed, no search by Lidarr.
    assert_eq!(
        writes(&t.r.web),
        vec![(Method::Post, "/api/v1/album".into()), (Method::Put, "/api/v1/album/monitor".into()), (Method::Post, "/api/v1/release".into())]
    );
    assert_eq!(t.r.web.st.lock().grabbed, ["nzb-1"]);
    let rec = t.r.lidarr.requests().into_iter().find(|r| r.release_group_id == RG_SECOND).unwrap();
    assert!(rec.quick);
}

#[tokio::test]
async fn lidarr_going_down_mid_download_keeps_the_tap() {
    let t = setup().await;
    t.taps.tap(tap_in()).await.unwrap();
    t.downloading(50.0);
    t.taps.follow().await;
    t.r.web.st.lock().down = true;
    t.taps.follow().await;
    assert_eq!(t.tap0().phase, TapPhase::Downloading);
    assert_eq!(t.tap0().message.as_deref(), Some(AWAY_NOTE));
}

#[tokio::test]
async fn the_setting_off_or_no_lidarr_says_where_to_turn_it_on() {
    let t = setup().await;
    let mut s = crate::settings::load(&t.r.db);
    s.lidarr_tap_to_get = false;
    crate::settings::save(&t.r.db, &s).unwrap();
    let e = t.taps.tap(tap_in()).await.unwrap_err();
    assert!(e.message().contains("Settings > Lidarr > More"), "{e}");
    assert!(t.r.web.st.lock().grabbed.is_empty());
}

#[tokio::test]
async fn the_first_request_ever_still_needs_its_name_typed() {
    let r = rig();
    let host = Arc::new(Host::default());
    let taps = Taps::new(r.lidarr.clone(), host);
    let out = taps.tap(tap_in()).await.unwrap();
    assert_eq!(out.needs.unwrap().kind, "firstTime");
    assert!(r.web.writes().is_empty());
}

#[tokio::test]
async fn the_preferred_fastest_setting_off_takes_lidarrs_own_first_choice() {
    let t = setup().await;
    let mut s = crate::settings::load(&t.r.db);
    s.lidarr_prefer_fastest = false;
    crate::settings::save(&t.r.db, &s).unwrap();
    t.taps.tap(tap_in()).await.unwrap();
    assert_eq!(t.r.web.st.lock().grabbed, ["t-1"]);
}

#[tokio::test]
async fn an_album_lidarr_already_lists_is_only_monitored_then_grabbed() {
    let t = setup().await;
    // Lidarr has the artist with all its albums (none monitored).
    t.r.lidarr.request(super::request_tests::input(super::mbpick::tests::RG_EP, "Small Hours", None)).await.unwrap();
    let before = t.r.web.writes().len();
    t.taps.tap(tap_in()).await.unwrap();
    assert_eq!(writes(&t.r.web)[before..].to_vec(), vec![(Method::Put, "/api/v1/album/monitor".into()), (Method::Post, "/api/v1/release".into())]);
    assert_eq!(t.r.web.st.lock().grabbed, ["nzb-1"]);
}

#[tokio::test]
async fn someone_who_doesnt_own_the_server_cant_get_a_song() {
    let t = setup().await;
    t.r.lidarr.set_owner(false);
    let e = t.taps.tap(tap_in()).await.unwrap_err();
    assert_eq!(e.to_string(), format!("invalid: {}", crate::lidarr::NOT_OWNER));
    assert!(t.taps.list().is_empty(), "no tap is followed");
    assert!(t.r.web.writes().is_empty(), "nothing goes to Lidarr");
}

#[tokio::test]
async fn the_setting_off_stops_a_request_from_someone_who_doesnt_own_the_server_too() {
    let t = setup().await;
    t.r.lidarr.set_owner(false);
    let mut s = crate::settings::load(&t.r.db);
    s.lidarr_tap_to_get = false;
    crate::settings::save(&t.r.db, &s).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let db = crate::db::DbHandle::open(dir.path().join("a.db")).unwrap();
    let relays = Arc::new(crate::social::listen::relay::Ntfy::new().unwrap());
    let asks = crate::asks::Asks::new(Arc::new(Guest), db, relays, Arc::new(parking_lot::RwLock::new(String::new())), "http://127.0.0.1:9".into());
    t.taps.set_requests(asks.clone());
    let e = t.taps.tap(tap_in()).await.unwrap_err();
    assert!(e.message().contains("Settings > Lidarr > More"), "{e}");
    assert!(asks.view().await.mine.is_empty(), "nothing asked of the owner");
}

/// The asking side of requests, for someone the server is shared with.
struct Guest;

#[async_trait]
impl crate::asks::AsksHost for Guest {
    async fn role(&self) -> crate::asks::Role {
        crate::asks::Role::Guest { machine_id: "demo-machine-0001".into(), token: crate::plex::token::Token::new("friend-token").unwrap() }
    }
    async fn people(&self) -> AppResult<Vec<crate::asks::Person>> {
        Ok(Vec::new())
    }
    fn lidarr_usable(&self) -> bool {
        false
    }
    async fn pick(&self, _: &crate::asks::wire::AskItem) -> Result<String, String> {
        Err("not here".into())
    }
    async fn protected(&self, _: &super::request::RequestInput) -> Option<bool> {
        Some(false)
    }
    async fn get(&self, _: super::request::RequestInput) -> AppResult<super::request::GetOutcome> {
        panic!("the asking side never gets anything itself")
    }
    fn record(&self, _: &str) -> Option<super::request::RequestRecord> {
        None
    }
    fn settings(&self) -> crate::asks::AskSettings {
        crate::asks::AskSettings { on: true, rules: Vec::new(), weekly_limit: 20, group_notices: true }
    }
    fn notify(&self, _: &str, _: &str) {}
    fn emit(&self, _: &str, _: serde_json::Value) {}
    fn now_ms(&self) -> u64 {
        crate::remote::peer::auth::now_ms()
    }
}

#[tokio::test]
async fn someone_who_doesnt_own_the_server_requests_instead_and_lidarr_never_hears() {
    let t = setup().await;
    t.r.lidarr.set_owner(false);
    let dir = tempfile::tempdir().unwrap();
    let db = crate::db::DbHandle::open(dir.path().join("a.db")).unwrap();
    let relays = Arc::new(crate::social::listen::relay::Ntfy::new().unwrap());
    let asks = crate::asks::Asks::new(Arc::new(Guest), db, relays, Arc::new(parking_lot::RwLock::new(String::new())), "http://127.0.0.1:9".into());
    t.taps.set_requests(asks.clone());
    let out = t.taps.tap(TapInput { thumb: Some("/library/metadata/1/thumb".into()), ..tap_in() }).await.unwrap();
    assert!(out.tap.is_none());
    assert_eq!(out.needs.map(|n| (n.kind, n.reason)), Some(("requested".to_string(), super::tap::REQUESTED_NOTE.to_string())));
    let mine = asks.view().await.mine;
    assert_eq!(mine.len(), 1);
    assert_eq!((mine[0].item.title.as_str(), mine[0].item.album.as_deref(), mine[0].item.song), ("Dawn", Some("Second Wind"), true));
    // A server path is never sent along.
    assert!(mine[0].item.thumb.is_none());
    assert!(t.taps.list().is_empty());
    assert!(writes(&t.r.web).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_copy_lidarr_cant_import_says_so_and_the_tap_carries_on_with_another() {
    let t = setup().await;
    t.taps.tap(tap_in()).await.unwrap();
    // Practice mode holds the clear back, and the tap says so.
    t.import_failed("2027-01-15T08:00:30Z");
    t.taps.follow().await;
    assert_eq!(t.tap0().phase, TapPhase::Importing);
    assert!(t.tap0().message.unwrap().contains("Practice mode"));
    for_real(&t.r);
    // The tap has it cleared itself, without waiting for the requests' follow.
    tokio::time::advance(Duration::from_secs(10)).await;
    t.taps.follow().await;
    assert!(t.r.web.st.lock().queue.is_empty());
    assert_eq!(t.tap0().phase, TapPhase::Searching);
    let note = "The copy Lidarr got couldn't be imported (has missing tracks). Platter cleared it and is looking for another.";
    assert_eq!(t.tap0().message.as_deref(), Some(note));
    t.taps.follow().await;
    assert_eq!((t.tap0().phase, t.tap0().message.as_deref()), (TapPhase::Searching, Some(note)));
    // The next copy is fine.
    t.finished();
    t.taps.follow().await;
    assert_eq!(t.tap0().phase, TapPhase::Playing);
}

#[tokio::test]
async fn a_failed_import_platter_wont_clear_fails_the_tap() {
    let t = setup().await;
    t.taps.tap(tap_in()).await.unwrap();
    for_real(&t.r);
    // Lidarr got it an hour before the tap: the user's own download.
    t.import_failed("2027-01-15T07:00:00Z");
    t.taps.follow().await;
    assert_eq!(t.tap0().phase, TapPhase::Failed);
    assert_eq!(t.tap0().message.as_deref(), Some("Lidarr couldn't download or import it: Has missing tracks"));
    assert_eq!(t.r.web.st.lock().queue.len(), 1, "left alone");
}

#[tokio::test]
async fn a_broken_copy_isnt_the_end_the_next_one_plays() {
    let t = setup().await;
    t.taps.tap(tap_in()).await.unwrap();
    let id = album_id(&t.r.web);
    t.downloading(40.0);
    t.taps.follow().await;
    // The download client couldn't put it together; Lidarr drops it.
    {
        let mut st = t.r.web.st.lock();
        st.queue.clear();
        st.history = vec![json!({"id": 5, "albumId": id, "downloadId": "dl1", "eventType": "downloadFailed", "date": "2027-01-15T08:01:00Z", "data": {"message": "Repair failed, not enough repair blocks"}})];
    }
    t.taps.follow().await;
    assert_eq!(t.tap0().phase, TapPhase::Searching);
    assert_eq!(t.tap0().message.as_deref(), Some("That copy was broken (Repair failed, not enough repair blocks). Getting another."));
    assert_eq!(t.tap0().progress, None);
    // Lidarr found another by itself.
    t.finished();
    t.taps.follow().await;
    assert_eq!(t.tap0().phase, TapPhase::Playing);
    assert_eq!(t.host.files.lock().len(), 1);
}

#[tokio::test]
async fn a_whole_cd_in_one_file_never_plays_as_the_song() {
    let t = setup().await;
    t.taps.tap(tap_in()).await.unwrap();
    t.finished();
    let dir = t.dl.path().join("Second Wind");
    for f in std::fs::read_dir(&dir).unwrap().flatten() {
        std::fs::remove_file(f.path()).unwrap();
    }
    std::fs::write(dir.join("Northlight - Second Wind.flac"), silence(2_900)).unwrap();
    t.taps.follow().await;
    assert!(t.host.files.lock().is_empty());
    assert_eq!(t.tap0().phase, TapPhase::Importing, "waits for the library instead");
}

#[tokio::test]
async fn a_download_still_unpacking_isnt_played() {
    let t = setup().await;
    t.taps.tap(tap_in()).await.unwrap();
    t.finished();
    {
        // Nothing left to download, and the client is still putting it together.
        let mut st = t.r.web.st.lock();
        st.queue[0]["status"] = json!("downloading");
        st.queue[0]["trackedDownloadState"] = json!("downloading");
    }
    t.taps.follow().await;
    assert!(t.host.files.lock().is_empty());
    assert_eq!(t.tap0().phase, TapPhase::Downloading);
}

#[tokio::test]
async fn a_paused_download_client_says_so() {
    let t = setup().await;
    t.taps.tap(tap_in()).await.unwrap();
    t.downloading(50.0);
    t.r.web.st.lock().queue[0]["status"] = json!("paused");
    t.taps.follow().await;
    assert_eq!((t.tap0().phase, t.tap0().message.as_deref()), (TapPhase::Downloading, Some(super::recover::PAUSED_NOTE)));
}

#[tokio::test(start_paused = true)]
async fn a_song_nothing_turned_up_for_is_looked_at_gently_and_doesnt_start_by_itself_much_later() {
    let t = setup().await;
    t.r.web.st.lock().releases.clear();
    t.taps.tap(tap_in()).await.unwrap();
    assert_eq!(t.tap0().phase, TapPhase::Waiting);
    t.taps.follow().await;
    let reads = t.r.web.log.lock().len();
    t.taps.follow().await;
    assert_eq!(t.r.web.log.lock().len(), reads, "not every couple of seconds");
    tokio::time::advance(WAITING_EVERY).await;
    t.taps.follow().await;
    assert!(t.r.web.log.lock().len() > reads);
    // It turns up long after: there to play, without taking over.
    tokio::time::advance(PLAYS_WITHIN).await;
    t.imported();
    t.in_library();
    t.taps.follow().await;
    assert_eq!(t.tap0().phase, TapPhase::Ready);
    assert!(t.host.library.lock().is_empty());
}

#[tokio::test(start_paused = true)]
async fn tapping_again_a_while_later_looks_again() {
    let t = setup().await;
    let releases = std::mem::take(&mut t.r.web.st.lock().releases);
    t.taps.tap(tap_in()).await.unwrap();
    t.taps.tap(tap_in()).await.unwrap();
    assert_eq!(count(&t.r.web, Method::Get, "/api/v1/release"), 1, "not on every tap");
    assert_eq!(t.taps.list().len(), 1);
    *t.r.now.lock() += 10 * 60;
    t.r.web.st.lock().releases = releases;
    let tap = t.taps.tap(tap_in()).await.unwrap().tap.unwrap();
    assert_eq!(tap.phase, TapPhase::Downloading);
    assert_eq!(t.r.web.st.lock().grabbed, ["nzb-1"]);
    assert_eq!(t.taps.list().len(), 1);
}

#[tokio::test]
async fn an_album_lidarr_never_found_is_looked_for_when_a_song_is_tapped() {
    let t = setup().await;
    // On Lidarr's own list for a while, with nothing coming.
    {
        let mut st = t.r.web.st.lock();
        st.artists.push(json!({"id": 5, "artistName": "Northlight", "foreignArtistId": super::mbpick::tests::ARTIST, "path": "/downloads/lidarr/Northlight", "monitored": true}));
        st.albums.push(json!({"id": 9, "title": "Second Wind", "foreignAlbumId": RG_SECOND, "artistId": 5, "monitored": true,
            "statistics": {"trackFileCount": 0, "trackCount": 10, "percentOfTracks": 0}}));
        st.history = vec![json!({"id": 1, "albumId": 9, "downloadId": "old", "eventType": "downloadFailed", "date": "2026-12-01T00:00:00Z"})];
    }
    let tap = t.taps.tap(tap_in()).await.unwrap().tap.unwrap();
    assert_eq!(tap.phase, TapPhase::Downloading, "{:?}", tap.message);
    assert_eq!(t.r.web.st.lock().grabbed, ["nzb-1"]);
    // Its downloads stay Lidarr's: never cleared.
    for_real(&t.r);
    t.import_failed("2027-01-15T08:00:30Z");
    t.taps.follow().await;
    assert_eq!(t.r.web.st.lock().queue.len(), 1);
}

#[tokio::test]
async fn a_tap_on_an_album_lidarrs_catalog_lacks_waits_and_says_so() {
    let t = setup().await;
    t.r.web.st.lock().lookup_empty = true;
    let tap = t.taps.tap(tap_in()).await.unwrap().tap.unwrap();
    assert_eq!((tap.phase, tap.message.as_deref()), (TapPhase::Waiting, Some(CATALOG_NOTE)));
    t.taps.follow().await;
    assert_eq!((t.tap0().phase, t.tap0().message.as_deref()), (TapPhase::Waiting, Some(CATALOG_NOTE)));
    t.r.web.st.lock().lookup_empty = false;
    *t.r.now.lock() += CATALOG_WAIT;
    t.r.lidarr.retry_queued().await.unwrap();
    assert_eq!(t.r.web.st.lock().grabbed, ["nzb-1"]);
}

#[tokio::test]
async fn a_tapped_song_lidarr_isnt_sure_about_asks_and_starts_over_with_another_copy() {
    let t = setup().await;
    super::request_tests::for_real(&t.r);
    t.taps.tap(tap_in()).await.unwrap();
    t.import_failed("2027-01-15T08:00:05Z");
    t.r.web.st.lock().queue[0]["trackedDownloadState"] = json!("importBlocked");
    t.taps.follow().await;
    *t.r.now.lock() += super::recover::BLOCKED_AFTER_S;
    t.r.lidarr.refresh_statuses().await.unwrap();
    let now = t.taps.step(t.tap0()).await;
    assert_eq!((now.phase, now.blocked.as_deref()), (TapPhase::Waiting, Some("dl77")), "{:?}", now.message);
    assert!(now.message.unwrap().contains("get another"));
    let rec = t.taps.another_copy(&now.request_id, "dl77").await.unwrap();
    assert_eq!(rec.state, super::status::RequestState::Downloading, "{:?}", rec.message);
    let now = t.tap0();
    assert_eq!((now.phase, now.blocked, now.message), (TapPhase::Downloading, None, None));
    assert!(now.wanted, "it still plays when it lands");
}
