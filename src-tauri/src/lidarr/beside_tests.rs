//! New releases by an artist whose files are curated: into Lidarr's own
//! folder for them, never near the curated one, and only what isn't held.

use serde_json::json;

use super::mbpick::tests::{ARTIST, RG_EP, RG_SECOND, RG_SINGLE};
use super::modes::{ArtistPrefs, ModeSetting};
use super::request_tests::{Rig, input, rig};
use super::status::RequestState;
use crate::web::Method;

pub(super) const CURATED: &str = "/data/media/music/Northlight";
pub(super) const OWN: &str = "/data/media/music/Lidarr/Northlight";

/// Northlight's files sit in [`CURATED`], some tagged as a build. Lidarr has
/// the artist at `path`, and its roots are staging and the folder beside.
pub(super) fn curate(r: &Rig, path: &str) {
    r.db.write(|c| {
        c.execute_batch(&format!(
            "INSERT INTO tracks (id, title, album_id, album_title, artist_id, artist_title, part_key, file) VALUES
               ('t1', 'Dawn', 'a1', 'First Light', 'ar1', 'Northlight', '/p/t1', '{CURATED}/First Light/01 Dawn.flac'),
               ('t2', 'Sketch', 'a2', 'Quiet Sketches (Build 2)', 'ar1', 'Northlight', '/p/t2', '{CURATED}/Quiet Sketches/01 Sketch.flac');
             INSERT INTO file_tags (part_key, status, version, release, scanned_at) VALUES
               ('/p/t1', 'ok', NULL, 'released', 1), ('/p/t2', 'ok', 'build', 'unreleased', 1);"
        ))?;
        Ok(())
    })
    .unwrap();
    // Not the first request ever, which wants the name typed.
    r.db.write(|c| crate::db::store::kv_set(c, "lidarr.typedConfirmed", "1")).unwrap();
    let s = crate::settings::Settings { lidarr_staging_folder: "/data/staging/music".into(), ..crate::settings::load(&r.db) };
    crate::settings::save(&r.db, &s).unwrap();
    let mut st = r.web.st.lock();
    st.staging_first = true;
    st.artists = vec![json!({"id": 5, "artistName": "Northlight", "foreignArtistId": ARTIST, "path": path, "monitored": true})];
}

pub(super) fn add_track(r: &Rig, id: &str, title: &str, album: &str, version: Option<&str>) {
    r.db.write(|c| {
        c.execute(
            "INSERT INTO tracks (id, title, album_id, album_title, artist_id, artist_title, part_key, file) VALUES (?1, ?2, ?3, 'x', 'ar1', 'Northlight', '/p/' || ?1, ?4)",
            [id, title, album, &format!("{CURATED}/First Light/{id}.flac")],
        )?;
        c.execute("INSERT INTO file_tags (part_key, status, version, scanned_at) VALUES ('/p/' || ?1, 'ok', ?2, 1)", rusqlite::params![id, version])?;
        Ok(())
    })
    .unwrap();
}

/// Every write Lidarr was sent, as method and path. None of them names the
/// curated folder, moves an artist or adds one.
pub(super) fn writes(r: &Rig) -> Vec<(Method, String)> {
    let w = r.web.writes();
    for (m, p, body) in &w {
        assert!(!body.contains(CURATED), "{m:?} {p} {body}");
        assert!(p != "/api/v1/artist" && !p.starts_with("/api/v1/artist/") && !p.starts_with("/api/v1/rootfolder"), "{m:?} {p}");
        assert!(*m != Method::Delete, "{p}");
    }
    w.into_iter().map(|(m, p, _)| (m, p)).collect()
}

async fn refused(r: &Rig, rg: &str, title: &str) -> String {
    let e = r.lidarr.request(input(rg, title, None)).await.unwrap_err().to_string();
    assert!(writes(r).is_empty(), "nothing sent");
    assert!(!e.contains("Type the album's name"), "{e}");
    e
}

#[tokio::test]
async fn a_new_release_goes_into_lidarrs_own_folder_beside_the_curated_one() {
    let r = rig();
    curate(&r, OWN);
    let p = r.lidarr.preview(&input(RG_SECOND, "Second Wind", None)).await.unwrap();
    assert_eq!((p.protected, p.destination.as_deref()), (false, Some(OWN)));
    let rec = r.lidarr.request_auto(input(RG_SECOND, "Second Wind", None)).await.unwrap();
    assert_eq!(rec.state, RequestState::Searching, "{:?}", rec.message);
    assert_eq!(rec.destination.as_deref(), Some(OWN));
    assert!(!rec.protected && !rec.added_artist);
    assert!(writes(&r).contains(&(Method::Post, "/api/v1/album".into())));
    let st = r.web.st.lock();
    let on: Vec<&str> = st.albums.iter().filter(|a| a["monitored"] == true).filter_map(|a| a["foreignAlbumId"].as_str()).collect();
    assert_eq!(on, [RG_SECOND], "only what was asked for");
    assert_eq!(st.artists.len(), 1);
    assert_eq!(st.artists[0]["path"], OWN, "the artist stays where it is");
}

/// The exclusion list stops import lists; an artist Lidarr has all the same
/// was put there on purpose.
#[tokio::test]
async fn an_excluded_artist_lidarr_has_can_get_a_release_but_never_an_excluded_one() {
    let r = rig();
    curate(&r, OWN);
    r.web.st.lock().exclusions = vec![ARTIST.to_uppercase()];
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", None)).await.unwrap();
    assert_eq!(rec.state, RequestState::Searching, "{:?}", rec.message);
    writes(&r);

    let r = rig();
    curate(&r, OWN);
    r.web.st.lock().exclusions = vec![RG_SECOND.to_uppercase()];
    let e = refused(&r, RG_SECOND, "Second Wind").await;
    assert!(e.contains("import list exclusions"), "{e}");
}

#[tokio::test]
async fn a_folder_that_touches_the_curated_files_gets_nothing() {
    for path in [CURATED, "/data/media/music/Northlight/New", "/data/media/music", "/elsewhere/Northlight", ""] {
        let r = rig();
        curate(&r, path);
        refused(&r, RG_SECOND, "Second Wind").await;
    }
}

#[tokio::test]
async fn an_artist_lidarr_keeps_in_staging_still_goes_to_staging() {
    let r = rig();
    curate(&r, "/data/staging/music/Northlight");
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", None)).await.unwrap();
    assert!(rec.protected);
    assert_eq!(rec.destination.as_deref(), Some("/data/staging/music/Northlight"));
}

/// Plex files nobody can read: where the curated folder is can't be proved.
#[tokio::test]
async fn nothing_is_sent_while_plex_doesnt_answer() {
    let r = rig();
    curate(&r, OWN);
    r.web.st.lock().plex_down = true;
    let _ = r.lidarr.request(input(RG_SECOND, "Second Wind", None)).await;
    r.lidarr.retry_queued().await.ok();
    assert!(writes(&r).is_empty());
}

#[tokio::test]
async fn a_release_held_under_the_same_title_is_never_asked_for() {
    let r = rig();
    curate(&r, OWN);
    r.db.write(|c| {
        // Curated and unmatched, so only its title says what it is.
        c.execute("UPDATE albums SET title = 'Second Wind (Early Mix)', matched = 0 WHERE id = 'a2'", [])?;
        Ok(())
    })
    .unwrap();
    let e = refused(&r, RG_SECOND, "Second Wind").await;
    assert!(e.contains("Second Wind"), "{e}");
}

#[tokio::test]
async fn a_single_whose_song_is_held_is_never_asked_for() {
    let r = rig();
    curate(&r, OWN);
    add_track(&r, "t8", "Second Wind", "a1", None);
    let e = refused(&r, RG_SINGLE, "Second Wind").await;
    assert_eq!(e, "invalid: You have Second Wind already, on \"First Light\", so Platter didn't ask Lidarr for it.");
}

#[tokio::test]
async fn a_single_on_someone_elses_album_is_held_too() {
    let r = rig();
    curate(&r, OWN);
    r.db.write(|c| {
        c.execute_batch(
            "INSERT INTO artists (id, title, sort_title) VALUES ('ar8', 'Harbor Choir', 'Harbor Choir');
             INSERT INTO albums (id, title, sort_title, artist_id, artist_title, matched) VALUES ('a8', 'Two Rooms', 'Two Rooms', 'ar8', 'Harbor Choir', 1);
             INSERT INTO tracks (id, title, album_id, album_title, artist_id, artist_title, track_artist, part_key) VALUES
               ('t8', 'Second Wind', 'a8', 'Two Rooms', 'ar8', 'Harbor Choir', 'Harbor Choir & Northlight', '/p/t8');",
        )?;
        crate::identity::index::rebuild(c)?;
        Ok(())
    })
    .unwrap();
    let e = refused(&r, RG_SINGLE, "Second Wind").await;
    assert!(e.contains("Two Rooms"), "{e}");
}

/// Bringing music over leaves out who's on the exclusion list, but not an
/// artist Lidarr keeps apart from the curated files.
#[tokio::test]
async fn an_excluded_artist_with_a_folder_apart_isnt_blocked_for_the_rest() {
    for (path, blocked) in [(OWN, 0), (CURATED, 1)] {
        let r = rig();
        curate(&r, path);
        r.web.st.lock().exclusions = vec![ARTIST.to_uppercase()];
        assert_eq!(crate::import::bring::blocked(&r.lidarr).await.unwrap().len(), blocked, "{path}");
        let left = crate::import::bring::LeftOut::read(&r.lidarr).await.unwrap();
        assert_eq!(left.by_name("Northlight").is_some(), blocked == 1, "{path}");
        assert!(left.kept.contains_key("northlight"), "{path}");
    }
}

/// A leak of the song isn't the release.
#[tokio::test]
async fn a_single_held_only_as_a_leak_is_asked_for() {
    let r = rig();
    curate(&r, OWN);
    add_track(&r, "t8", "Second Wind", "a1", Some("leak"));
    let rec = r.lidarr.request(input(RG_SINGLE, "Second Wind", None)).await.unwrap();
    assert_eq!(rec.state, RequestState::Searching, "{:?}", rec.message);
    assert_eq!(rec.destination.as_deref(), Some(OWN));
}

/// A better copy would be swapped into the curated files.
#[tokio::test]
async fn no_better_copy_is_asked_for() {
    let r = rig();
    curate(&r, OWN);
    let staging = super::request::Dest::Staging { album_id: "a1".into(), current: super::quality::Rank(320), current_label: "MP3".into() };
    // The album the better copy is of.
    r.db.write(|c| Ok(c.execute("UPDATE albums SET title = 'Second Wind' WHERE id = 'a1'", [])?)).unwrap();
    let record = r.lidarr.new_record(&input(RG_SECOND, "Second Wind", None), RG_SECOND.into(), false);
    let e = r.lidarr.send_to(record, &staging, super::request::Speed::Usual).await.unwrap_err().to_string();
    assert!(e.contains("as they are"), "{e}");
    assert!(writes(&r).is_empty());
}

/// Protected by choice alone, nothing tagged, with the files in the very
/// folder Lidarr uses.
#[tokio::test]
async fn an_artist_chosen_protected_in_lidarrs_own_folder_gets_nothing_there() {
    let r = rig();
    curate(&r, OWN);
    r.db.write(|c| {
        c.execute_batch(&format!(
            "DELETE FROM file_tags; DELETE FROM album_tags; DELETE FROM tracks WHERE id = 't2';
             UPDATE tracks SET file = '{OWN}/First Light/01 Dawn.flac' WHERE id = 't1';"
        ))?;
        Ok(())
    })
    .unwrap();
    r.lidarr.save_prefs(ARTIST, &ArtistPrefs { mode: ModeSetting::Protected, ..Default::default() }).unwrap();
    let m = r.lidarr.modes_now().await.unwrap();
    assert!(m[0].protected() && !m[0].beside && m[0].curated_files == 0, "{m:?}");
    let e = refused(&r, RG_EP, "Small Hours").await;
    assert!(e.contains("protected artist"), "{e}");
    // The same artist, not protected, is Lidarr's to add to.
    r.lidarr.save_prefs(ARTIST, &ArtistPrefs { mode: ModeSetting::Managed, ..Default::default() }).unwrap();
    assert_eq!(r.lidarr.request(input(RG_EP, "Small Hours", None)).await.unwrap().state, RequestState::Searching);
}

/// Both names are right and the disks aren't: Lidarr's folder shows the
/// curated albums.
#[tokio::test]
async fn a_folder_that_shows_the_curated_albums_under_another_name_gets_nothing() {
    let r = rig();
    curate(&r, OWN);
    r.web.st.lock().folders = vec!["First Light (2019)".into(), "Quiet Sketches (Build 2)".into()];
    refused(&r, RG_SECOND, "Second Wind").await;
    // A few releases of its own are fine.
    r.web.st.lock().folders = vec!["First Light (2019)".into(), "Another (2024)".into()];
    r.lidarr.request(input(RG_SECOND, "Second Wind", None)).await.unwrap();
}

/// Lidarr makes the folder with the first download. Until then it answers
/// with what's above it, which says nothing about the artist's folder.
#[tokio::test]
async fn a_folder_that_isnt_there_yet_is_fine() {
    let r = rig();
    curate(&r, OWN);
    {
        let mut st = r.web.st.lock();
        st.no_folder = true;
        st.folders = vec!["First Light".into(), "Quiet Sketches".into()];
    }
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", None)).await.unwrap();
    assert_eq!(rec.state, RequestState::Searching, "{:?}", rec.message);
    assert_eq!(rec.destination.as_deref(), Some(OWN));
    writes(&r);
}

/// Where Lidarr keeps the artist is read for every request, not once.
#[tokio::test]
async fn the_folder_is_read_again_for_every_request() {
    let r = rig();
    curate(&r, OWN);
    r.lidarr.request(input(RG_SECOND, "Second Wind", None)).await.unwrap();
    let n = r.web.writes().len();
    r.web.st.lock().artists[0]["path"] = json!(CURATED);
    r.lidarr.request(input(RG_EP, "Small Hours", None)).await.unwrap_err();
    assert_eq!(r.web.writes().len(), n, "seconds later, and nothing sent");
}

/// The artist's folder is moved onto the curated files after the request:
/// no search goes out again, by hand or on its own.
#[tokio::test]
async fn nothing_is_searched_again_once_the_folder_is_the_curated_one() {
    let r = rig();
    curate(&r, OWN);
    let rec = r.lidarr.request(input(RG_SECOND, "Second Wind", None)).await.unwrap();
    assert_eq!(rec.state, RequestState::Searching, "{:?}", rec.message);
    r.web.st.lock().artists[0]["path"] = json!(CURATED);
    let n = r.web.writes().len();
    let e = r.lidarr.search_again(&rec.id).await.unwrap_err().to_string();
    assert!(e.contains("Northlight"), "{e}");
    *r.now.lock() += 2 * 86_400;
    r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!(r.web.writes().len(), n, "no search went out");
    // The next catch-up stops Lidarr looking for it by itself.
    r.lidarr.catch_up().await.unwrap();
    let st = r.web.st.lock();
    assert!(st.albums.iter().all(|a| a["monitored"] != true), "{:?}", st.albums);
}

#[test]
fn an_older_desktops_list_of_artists_opens_no_folder() {
    let old: super::homeside::SharedMode = serde_json::from_value::<super::homeside::SharedMode>(json!({
        "key": ARTIST, "name": "Northlight", "mbid": ARTIST, "artistId": "ar1", "folder": CURATED, "lidarrId": 5, "lidarrPath": OWN,
        "mode": super::modes::Mode::Protected, "setting": ModeSetting::Auto, "auto": super::modes::Mode::Protected, "releaseGroups": []
    }))
    .unwrap();
    assert!(!old.beside && old.titles.is_empty());
}
