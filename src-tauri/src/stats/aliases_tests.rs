//! One artist under two names: a shared MusicBrainz id or "Same artist as..."
//! makes their plays one artist's in top lists, counts, Wrapped and Play these.

use std::sync::Arc;

use rusqlite::{Connection, params};

use super::aliases::{self, Aliases};
use super::tests::{MIN, add_track, db, local_ms, play};
use super::*;
use crate::sync::SyncStore;

fn artist(c: &Connection, id: &str, title: &str, mbid: Option<&str>) {
    c.execute("INSERT INTO artists (id, title, sort_title, thumb, mbid) VALUES (?1, ?2, ?2, ?3, ?4)", params![id, title, format!("/a/{id}"), mbid])
        .unwrap();
}

/// An artist with one album and one song (`t<id>`).
fn act(c: &Connection, id: &str, title: &str, mbid: Option<&str>) {
    artist(c, id, title, mbid);
    let al = format!("al{id}");
    c.execute(
        "INSERT INTO albums (id, title, sort_title, artist_id, artist_title, thumb) VALUES (?1, ?2, ?2, ?3, ?4, ?5)",
        params![al, format!("{title} LP"), id, title, format!("/al/{al}")],
    )
    .unwrap();
    add_track(c, &format!("t{id}"), &format!("{title} song"), (&al, &format!("{title} LP")), (id, title), "[]");
}

fn plays(c: &Connection, track: &str, at: &str, n: u32) {
    let t = local_ms(c, at);
    for i in 0..n {
        play(c, track, t + i as i64 * 10 * MIN as i64, 4 * MIN);
    }
}

fn year(y: i64) -> Days {
    Days { lo: days_from_civil(y, 1, 1), hi: days_from_civil(y, 12, 31), all: false }
}

fn names(top: &[TopArtist]) -> Vec<(&str, i64)> {
    top.iter().map(|a| (a.name.as_str(), a.plays)).collect()
}

/// "Northwind" renamed itself "The Northwinds"; Plex holds both, matched to one id.
fn renamed(c: &mut Connection) {
    act(c, "1", "Northwind", Some("aaaa0000-0000-4000-8000-000000000001"));
    act(c, "2", "The Northwinds", Some("aaaa0000-0000-4000-8000-000000000001"));
    act(c, "3", "Copper Hollow", Some("bbbb0000-0000-4000-8000-000000000002"));
    plays(c, "t1", "2025-03-01 10:00:00", 3);
    plays(c, "t2", "2025-06-01 10:00:00", 5);
    plays(c, "t3", "2025-04-01 10:00:00", 6);
    refresh(c).unwrap();
}

#[test]
fn a_shared_musicbrainz_id_makes_one_artist_under_the_name_played_most() {
    let mut c = db();
    renamed(&mut c);
    let d = year(2025);
    let top = top_artists(&c, d, 10).unwrap();
    assert_eq!(names(&top), vec![("The Northwinds", 8), ("Copper Hollow", 6)]);
    assert_eq!(top[0].artist_id.as_deref(), Some("2"), "the row opens the name played most");
    assert_eq!(top[0].ms, 8 * 4 * MIN as i64);
    let o = overview(&c, d, 10).unwrap();
    assert_eq!(o.totals.artists, 2);
    assert_eq!(names(&o.top_artists), names(&top));
    // A limit counts merged rows.
    assert_eq!(names(&top_artists(&c, d, 1).unwrap()), vec![("The Northwinds", 8)]);
    // All time reads the whole-history table the same way.
    let all = Days { all: true, ..d };
    assert_eq!(names(&top_artists(&c, all, 10).unwrap()), vec![("The Northwinds", 8), ("Copper Hollow", 6)]);
    assert_eq!(distinct_artists(&c, all).unwrap(), 2);
}

#[test]
fn wrapped_and_recaps_count_the_artist_once() {
    let mut c = db();
    renamed(&mut c);
    let w = wrapped::wrapped(&c, 2025).unwrap();
    assert_eq!(names(&w.top_artists), vec![("The Northwinds", 8), ("Copper Hollow", 6)]);
    assert_eq!(w.totals.artists, 2);
    assert_eq!(w.new_artists, 2, "two names first played this year are one new artist");
    let r = month_recap(&c, "2025-06").unwrap();
    assert_eq!(names(&r.top_artists), vec![("The Northwinds", 5)]);
}

#[test]
fn an_artist_heard_before_under_the_old_name_is_not_new() {
    let mut c = db();
    renamed(&mut c);
    plays(&c, "t1", "2024-11-01 10:00:00", 1);
    refresh(&mut c).unwrap();
    let w = wrapped::wrapped(&c, 2025).unwrap();
    assert_eq!(w.new_artists, 1, "only Copper Hollow is new");
    let m = moments(&c, year(2025)).unwrap();
    assert_eq!(m.new_artists, Some(1));
    assert_eq!(m.discovery.map(|x| x.artist.name), Some("Copper Hollow".into()));
}

#[test]
fn play_these_takes_songs_under_both_names() {
    let mut c = db();
    renamed(&mut c);
    let ids = play_ids(&c, year(2025), TopKind::Artists, 10).unwrap();
    assert_eq!(ids.len(), 3);
    assert!(ids.contains(&"t1".to_string()) && ids.contains(&"t2".to_string()));
}

#[test]
fn different_ids_and_no_ids_stay_apart() {
    let mut c = db();
    act(&c, "1", "Lumen Drift", Some("cccc0000-0000-4000-8000-000000000003"));
    act(&c, "2", "Lumen Drift Trio", Some("dddd0000-0000-4000-8000-000000000004"));
    act(&c, "3", "Saltmarsh", None);
    act(&c, "4", "Saltmarsh Band", None);
    for t in ["t1", "t2", "t3", "t4"] {
        plays(&c, t, "2025-02-02 09:00:00", 2);
    }
    refresh(&mut c).unwrap();
    assert!(aliases::groups(&c).unwrap().is_empty());
    assert_eq!(top_artists(&c, year(2025), 10).unwrap().len(), 4);
}

#[test]
fn same_artist_as_merges_by_hand_and_undoes() {
    let dir = tempfile::tempdir().unwrap();
    let h = crate::db::DbHandle::open(dir.path().join("a.db")).unwrap();
    h.write(|c| {
        act(c, "1", "Kestrel Lane", None);
        act(c, "2", "Kestrel", None);
        act(c, "3", "Marrow Bell", None);
        plays(c, "t1", "2025-05-05 08:00:00", 2);
        plays(c, "t2", "2025-05-06 08:00:00", 4);
        plays(c, "t3", "2025-05-07 08:00:00", 3);
        refresh(c).map(|_| ())
    })
    .unwrap();
    let store = SyncStore::new(h.clone(), "dev1");
    let a = Aliases::with_clock(store.clone(), Arc::new(|| 1_700_000_000));
    let top = |h: &crate::db::DbHandle| h.read(|c| top_artists(c, year(2025), 10)).unwrap();
    assert_eq!(names(&top(&h)), vec![("Kestrel", 4), ("Marrow Bell", 3), ("Kestrel Lane", 2)]);

    let list = a.set("Kestrel Lane", "Kestrel Lane", "kestrel", "Kestrel", true).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!((list[0].key.as_str(), list[0].same_as.as_str(), list[0].name.as_str()), ("kestrel lane", "kestrel", "Kestrel Lane"));
    assert_eq!(names(&top(&h)), vec![("Kestrel", 6), ("Marrow Bell", 3)]);
    assert_eq!(h.read(|c| distinct_artists(c, year(2025))).unwrap(), 2);
    // Kept in the sync store, keyed by the artist's stats key.
    assert!(store.get(&crate::sync::store::ARTIST_ALIASES, "kestrel lane").unwrap().is_some());

    // A third name joins the same artist through either side.
    a.set("marrow bell", "Marrow Bell", "kestrel lane", "Kestrel Lane", true).unwrap();
    assert_eq!(names(&top(&h)), vec![("Kestrel", 9)]);

    assert!(a.set("kestrel", "", "Kestrel", "", true).is_err(), "not the same as itself");
    assert!(a.set(" ", "", "kestrel", "", true).is_err());

    a.set("marrow bell", "", "", "", false).unwrap();
    let list = a.set("kestrel lane", "", "", "", false).unwrap();
    assert!(list.is_empty());
    assert_eq!(names(&top(&h)), vec![("Kestrel", 4), ("Marrow Bell", 3), ("Kestrel Lane", 2)]);
}

#[test]
fn played_artists_for_the_picker() {
    let mut c = db();
    renamed(&mut c);
    let all = aliases::played_artists(&c, "", 10).unwrap();
    assert_eq!(all.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), vec!["Copper Hollow", "The Northwinds", "Northwind"]);
    let some = aliases::played_artists(&c, "NORTH", 10).unwrap();
    assert_eq!(some.len(), 2);
}

#[test]
fn fold_adds_up_and_keeps_the_most_played_key() {
    let g: aliases::Groups = [("a", "a"), ("b", "a"), ("c", "a")].into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let rows = vec![("x".to_string(), 9, 1), ("b".to_string(), 5, 5), ("a".to_string(), 3, 3), ("c".to_string(), 2, 2)];
    assert_eq!(aliases::fold(&rows, &g), vec![("b".to_string(), 10, 10), ("x".to_string(), 9, 1)]);
    assert_eq!(aliases::members(&["b".to_string()], &g).len(), 3);
}

#[test]
fn homes_top_artists_list_one_artist_under_the_name_played_most() {
    let c = db();
    artist(&c, "1", "Northwind", Some("aaaa0000-0000-4000-8000-000000000001"));
    artist(&c, "2", "The Northwinds", Some("aaaa0000-0000-4000-8000-000000000001"));
    artist(&c, "3", "Copper Hollow", None);
    artist(&c, "4", "Saltmarsh", None);
    for (id, n) in [("1", 30), ("2", 12), ("3", 35), ("4", 0)] {
        c.execute("UPDATE artists SET view_count = ?2 WHERE id = ?1", params![id, n]).unwrap();
    }
    let top = crate::db::queries::top_artists(&c, 10).unwrap();
    assert_eq!(top.iter().map(|a| (a.title.as_str(), a.view_count)).collect::<Vec<_>>(), vec![("Northwind", 42), ("Copper Hollow", 35)]);
}

#[test]
fn sync_keeps_each_artists_musicbrainz_id() {
    let mut c = db();
    let m: crate::plex::client::PlexMetadata = serde_json::from_value(serde_json::json!({
        "ratingKey": "7", "title": "Northwind", "type": "artist",
        "Guid": [{"id": "mbid://AAAA0000-0000-4000-8000-000000000001"}]
    }))
    .unwrap();
    let a = m.to_artist();
    assert_eq!(a.mbid.as_deref(), Some("AAAA0000-0000-4000-8000-000000000001"));
    let tx = c.transaction().unwrap();
    crate::db::store::upsert_artists(&tx, &[a], 1).unwrap();
    tx.commit().unwrap();
    let got: Option<String> = c.query_row("SELECT mbid FROM artists WHERE id = '7'", [], |r| r.get(0)).unwrap();
    assert_eq!(got.as_deref(), Some("aaaa0000-0000-4000-8000-000000000001"), "kept lower-case so ids compare");
}

#[test]
fn a_read_without_guids_keeps_the_musicbrainz_id() {
    let mut c = db();
    let full: crate::plex::client::PlexMetadata = serde_json::from_value(serde_json::json!({
        "ratingKey": "7", "title": "Northwind", "type": "artist",
        "Guid": [{"id": "mbid://aaaa0000-0000-4000-8000-000000000001"}]
    }))
    .unwrap();
    // A live or quick update: the same artist, no guids.
    let quick: crate::plex::client::PlexMetadata =
        serde_json::from_value(serde_json::json!({"ratingKey": "7", "title": "Northwind", "type": "artist"})).unwrap();
    for m in [full, quick] {
        let tx = c.transaction().unwrap();
        crate::db::store::upsert_artists(&tx, &[m.to_artist()], 1).unwrap();
        tx.commit().unwrap();
    }
    let got: Option<String> = c.query_row("SELECT mbid FROM artists WHERE id = '7'", [], |r| r.get(0)).unwrap();
    assert_eq!(got.as_deref(), Some("aaaa0000-0000-4000-8000-000000000001"));
}

#[test]
fn the_cache_reads_every_artist_again_once_for_their_ids() {
    let mut c = rusqlite::Connection::open_in_memory().unwrap();
    crate::db::schema::migrate_to(&mut c, 46).unwrap();
    c.execute("INSERT INTO sync_state (id, section_id, section_uuid, last_sync_at, last_full_sync_at) VALUES (1, '1', 'u', 100, 100)", []).unwrap();
    crate::db::schema::migrate(&mut c).unwrap();
    let full: Option<i64> = c.query_row("SELECT last_full_sync_at FROM sync_state", [], |r| r.get(0)).unwrap();
    assert_eq!(full, None, "the next library sync is a full one");
}

/// The renamed pair, in a database the Settings switch and the store can reach.
fn renamed_handle() -> (tempfile::TempDir, crate::db::DbHandle, Aliases) {
    let dir = tempfile::tempdir().unwrap();
    let h = crate::db::DbHandle::open(dir.path().join("a.db")).unwrap();
    h.write(|c| {
        renamed(c);
        Ok(())
    })
    .unwrap();
    let a = Aliases::with_clock(SyncStore::new(h.clone(), "dev1"), Arc::new(|| 1_700_000_000));
    (dir, h, a)
}

#[test]
fn joining_by_musicbrainz_id_can_be_switched_off() {
    let (_d, h, _a) = renamed_handle();
    let top = |h: &crate::db::DbHandle| h.read(|c| top_artists(c, year(2025), 10)).unwrap();
    assert_eq!(names(&top(&h)), vec![("The Northwinds", 8), ("Copper Hollow", 6)]);
    assert_eq!(h.read(aliases::auto_pairs).unwrap().len(), 1);
    let mut s = crate::settings::load(&h);
    assert!(s.artist_aliases_auto, "on by default");
    assert!(crate::settings::SYNCED_SETTINGS.contains(&"artistAliasesAuto"));
    s.artist_aliases_auto = false;
    crate::settings::save(&h, &s).unwrap();
    assert_eq!(names(&top(&h)), vec![("Copper Hollow", 6), ("The Northwinds", 5), ("Northwind", 3)]);
    assert!(h.read(aliases::auto_pairs).unwrap().is_empty());
    assert_eq!(h.read(|c| crate::db::queries::top_artists(c, 10)).unwrap().len(), 0, "no view counts here; just no error");
}

#[test]
fn not_the_same_artist_keeps_a_matched_pair_apart_and_undoes() {
    let (_d, h, a) = renamed_handle();
    let top = |h: &crate::db::DbHandle| h.read(|c| top_artists(c, year(2025), 10)).unwrap();
    let pairs = h.read(aliases::auto_pairs).unwrap();
    assert_eq!((pairs[0].name.as_str(), pairs[0].same_as_name.as_str()), ("Northwind", "The Northwinds"));
    let list = a.apart("northwind", "Northwind", "the northwinds", "The Northwinds", true).unwrap();
    assert!(list[0].apart && list[0].key == "northwind");
    assert_eq!(names(&top(&h)), vec![("Copper Hollow", 6), ("The Northwinds", 5), ("Northwind", 3)]);
    assert!(h.read(aliases::auto_pairs).unwrap().is_empty());
    // Kept in the sync store, so other devices keep them apart too.
    let id = aliases::apart_key("the northwinds", "northwind");
    assert!(a.list().unwrap().iter().any(|r| r.apart) && id.starts_with("apart:") && id.len() < 40);
    a.apart("the northwinds", "", "northwind", "", false).unwrap();
    assert_eq!(names(&top(&h)), vec![("The Northwinds", 8), ("Copper Hollow", 6)]);
}

#[test]
fn undo_takes_back_a_merge_made_from_either_side() {
    let (_d, h, a) = renamed_handle();
    a.set("copper hollow", "Copper Hollow", "brass ring", "Brass Ring", true).unwrap();
    // The same pair the other way round (from another device, say).
    a.set("brass ring", "Brass Ring", "copper hollow", "Copper Hollow", true).unwrap();
    assert!(a.set("copper hollow", "", "", "", false).unwrap().is_empty(), "both directions gone");
    let _ = h;
}

#[test]
fn a_name_two_artists_with_different_ids_share_joins_nothing() {
    let mut c = db();
    act(&c, "1", "Echo", Some("eeee0000-0000-4000-8000-000000000005"));
    act(&c, "2", "Echo Lake", Some("eeee0000-0000-4000-8000-000000000005"));
    // Another library artist called Echo with another id.
    artist(&c, "9", "Echo", Some("ffff0000-0000-4000-8000-000000000006"));
    plays(&c, "t1", "2025-02-02 09:00:00", 2);
    plays(&c, "t2", "2025-02-02 09:00:00", 1);
    refresh(&mut c).unwrap();
    // Echo's plays came from another app: by name only.
    c.execute("UPDATE stats_artist SET artist_id = NULL WHERE artist_key = 'echo'", []).unwrap();
    // Two library artists are called Echo, with different ids: no guess.
    assert!(aliases::groups(&c).unwrap().is_empty());
}

#[test]
fn the_joined_top_list_keeps_its_limit_in_range() {
    let mut c = db();
    renamed(&mut c);
    assert_eq!(top_artists(&c, year(2025), 0).unwrap().len(), 1, "at least one row");
    assert_eq!(top_artists(&c, year(2025), u32::MAX).unwrap().len(), 2);
}


/// The library shows them once, with the albums of both on one page.
#[test]
fn the_library_shows_one_artist_with_the_albums_of_both_names() {
    use crate::db::{PopularSource, SearchFilter};
    use crate::db::{merge, queries, search};
    let mut c = db();
    act(&c, "1", "Kanye West", None);
    act(&c, "2", "Ye", None);
    act(&c, "3", "Northwind", Some("aaaa0000-0000-4000-8000-000000000001"));
    act(&c, "4", "The Northwinds", Some("aaaa0000-0000-4000-8000-000000000001"));
    act(&c, "5", "Yearling", None);
    // Kanye West has one more album, so that's the name shown.
    c.execute("INSERT INTO albums (id, title, sort_title, artist_id, artist_title) VALUES ('al1b', 'Second', 'Second', '1', 'Kanye West')", []).unwrap();
    assert_eq!(merge::rejoin_artists(&mut c).unwrap(), 2);
    assert_eq!(merge::shown_as(&c, "2").unwrap(), "1");
    assert_eq!(merge::shown_as(&c, "1").unwrap(), "1");
    assert_eq!(merge::names_of(&c, "2").unwrap(), ["2", "1"]);
    assert_eq!(merge::names_of(&c, "5").unwrap(), ["5"]);
    let page = queries::artist_page_with(&c, "1", PopularSource::MyPlays, None).unwrap();
    let mut albums: Vec<&str> = page.sections.iter().flat_map(|s| s.albums.iter().map(|a| a.id.as_str())).collect();
    albums.sort();
    assert_eq!(albums, ["al1", "al1b", "al2"]);
    assert_eq!(queries::artist_albums(&c, "2", 10).unwrap().len(), 3);
    // A name typed as it is now opens the artist, first, once.
    let shown = |c: &Connection, q: &str| -> Vec<String> {
        let r = search::search_conn(c, &Default::default(), 1, q, SearchFilter::All, None, 0, true, true).unwrap();
        r.artists.into_iter().map(|a| a.title).collect()
    };
    assert_eq!(shown(&c, "ye")[0], "Kanye West");
    assert!(!shown(&c, "ye").contains(&"Ye".to_string()));
    assert_eq!(shown(&c, "kanye west"), ["Kanye West"]);
    // The same when the library only has the older name.
    c.execute("DELETE FROM artists WHERE id = '2'", []).unwrap();
    merge::rejoin_artists(&mut c).unwrap();
    assert_eq!(shown(&c, "ye")[0], "Kanye West");
}

#[test]
fn the_library_keeps_artists_apart_when_told_to() {
    use crate::db::merge;
    let (_d, h, a) = renamed_handle();
    let joined = || h.write(merge::rejoin_artists).unwrap();
    assert_eq!(joined(), 1);
    a.apart("northwind", "Northwind", "the northwinds", "The Northwinds", true).unwrap();
    assert_eq!(joined(), 0);
    a.apart("northwind", "Northwind", "the northwinds", "The Northwinds", false).unwrap();
    assert_eq!(joined(), 1);
    // By hand, whatever the ids say.
    a.set("copper hollow", "Copper Hollow", "northwind", "Northwind", true).unwrap();
    assert_eq!(joined(), 2);
}

/// Two libraries, both with both names: each library's own view shows the
/// artist once too, whichever library the merged view takes them from.
#[test]
fn each_library_shows_an_artist_with_two_names_once() {
    use crate::db::merge::{self, ServerView, ViewFilter};
    use crate::db::queries;
    use crate::db::types::ArtistSort;
    let mut c = db();
    for (tag, src) in [("aaaaaaaa", ""), ("bbbbbbbb", "bbbbbbbb/1")] {
        act(&c, &format!("{tag}:1"), "Kanye West", None);
        act(&c, &format!("{tag}:2"), "Ye", None);
        for t in ["artists", "albums", "tracks"] {
            c.execute(&format!("UPDATE {t} SET src = ?1 WHERE id LIKE '%{tag}%'"), [src]).unwrap();
        }
    }
    // The other library has more filed under the new name.
    c.execute(
        "INSERT INTO albums (id, title, sort_title, artist_id, artist_title, src) VALUES ('bbbbbbbb:x', 'More', 'More', 'bbbbbbbb:2', 'Ye', 'bbbbbbbb/1')",
        [],
    )
    .unwrap();
    merge::rejoin_artists(&mut c).unwrap();
    assert_eq!(merge::shown_as(&c, "aaaaaaaa:2").unwrap(), "aaaaaaaa:1");
    assert_eq!(merge::shown_as(&c, "bbbbbbbb:1").unwrap(), "bbbbbbbb:2");
    assert_eq!(merge::names_of(&c, "bbbbbbbb:1").unwrap(), ["bbbbbbbb:1", "bbbbbbbb:2"]);
    let listed = |view: &ServerView| -> Vec<String> {
        queries::artists_on(&c, ArtistSort::default(), 0, 10, view).unwrap().items.into_iter().map(|a| a.id).collect()
    };
    let other = ServerView::Server("bbbbbbbb".into());
    assert_eq!(listed(&ServerView::All), ["aaaaaaaa:1"]);
    assert_eq!(listed(&other), ["bbbbbbbb:2"]);
    let f = ViewFilter::load(&c, &other).unwrap();
    assert!(f.shows("bbbbbbbb:2") && !f.shows("bbbbbbbb:1"));
}

#[test]
fn a_name_kept_apart_from_one_of_three_joins_neither() {
    use crate::db::merge;
    let (_d, h, a) = renamed_handle();
    h.write(|c| {
        act(c, "0", "Northwind Trio", Some("aaaa0000-0000-4000-8000-000000000001"));
        Ok(())
    })
    .unwrap();
    // Two of the three are kept apart, so the third says nothing either way.
    a.apart("northwind", "Northwind", "the northwinds", "The Northwinds", true).unwrap();
    assert_eq!(h.write(merge::rejoin_artists).unwrap(), 0);
    assert_eq!(h.read(|c| merge::names_of(c, "1")).unwrap(), ["1"]);
}

/// With no plays under one of the names, Settings still lists the pair, so
/// it can be split.
#[test]
fn a_pair_joined_in_the_library_is_listed_before_its_first_play() {
    use crate::db::merge;
    let (_d, h, a) = renamed_handle();
    h.write(|c| {
        act(c, "7", "Kanye West", None);
        act(c, "8", "Ye", None);
        merge::rejoin_artists(c)
    })
    .unwrap();
    let pairs = h.read(aliases::auto_pairs).unwrap();
    assert_eq!(pairs.len(), 2, "the played pair once, and this one: {pairs:?}");
    let p = pairs.iter().find(|p| p.key == "ye").unwrap();
    assert_eq!((p.same_as.as_str(), p.same_as_name.as_str()), ("kanye west", "Kanye West"));
    a.apart(&p.key, &p.name, &p.same_as, &p.same_as_name, true).unwrap();
    h.write(merge::rejoin_artists).unwrap();
    assert_eq!(h.read(|c| merge::shown_as(c, "8")).unwrap(), "8");
    assert_eq!(h.read(aliases::auto_pairs).unwrap().len(), 1);
}

/// Hidden, followed or played under the other name: it's the same artist.
#[test]
fn hiding_and_following_know_both_names() {
    use crate::db::merge;
    use crate::hidden::{Hidden, HiddenIds, HiddenKind, HideRequest, SyncHidden};
    use crate::social::follows::{self, FollowedArtist};
    struct Quiet;
    impl crate::plex::state::EventSink for Quiet {
        fn emit(&self, _: &str, _: serde_json::Value) {}
    }
    let (_d, h, _a) = renamed_handle();
    let store = SyncStore::new(h.clone(), "dev1");
    let hidden = Hidden::new(Arc::new(SyncHidden(store)), HiddenIds::default(), Arc::new(Quiet), Arc::new(|| 1));
    let req = |id: &str| HideRequest { kind: HiddenKind::Artist, id: id.into(), title: "N".into(), subtitle: None, thumb: None };
    hidden.set(req("2"), true).unwrap();
    assert!(!hidden.ids().get().hides("t", "1"), "two artists so far");
    h.write(merge::rejoin_artists).unwrap();
    let shown = h.read(|c| merge::shown_as(c, "2")).unwrap();
    assert_eq!(shown, "1");
    hidden.library_changed();
    assert!(hidden.ids().get().hides("t", "1") && hidden.ids().get().hides("t", "2"));
    assert_eq!(hidden.list().unwrap()[0].id, "1", "the page that shows them says hidden");
    assert!(hidden.set(req("1"), false).unwrap().is_empty());
    assert!(!hidden.ids().get().hides("t", "2"));

    let f = |id: &str| FollowedArtist { id: id.into(), title: "N".into(), thumb: None, followed_at: 1, just_show: false, mbid: None };
    let list = vec![f("2"), f("3")];
    let ids: Vec<String> = follows::as_shown(&h, list.clone()).into_iter().map(|f| f.id).collect();
    assert_eq!(ids, ["1", "3"]);
    assert_eq!(follows::followed_as(&h, &list, "1"), "2");
    assert_eq!(follows::followed_as(&h, &list, "9"), "9");
    h.write(|c| Ok(c.execute("UPDATE albums SET added_at = 100", [])?)).unwrap();
    let new = h.read(|c| follows::releases(c, &[f("2")], 50, 10)).unwrap();
    assert_eq!(new.len(), 2, "albums under either name");

    // Home: played from the page of the name that isn't shown.
    h.write(|c| {
        c.execute("INSERT INTO listen_log (rating_key, started_at, duration_ms, context_kind, context_id) VALUES ('t2', 5000, 1000, 'artist', '2')", [])?;
        Ok(())
    })
    .unwrap();
    let recent = h.read(|c| crate::db::queries::recently_played(c, 5)).unwrap();
    assert_eq!(recent.iter().map(|i| i.key()).filter(|k| k.0 == "artist").collect::<Vec<_>>(), [("artist", "1")]);
}
