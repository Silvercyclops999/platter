//! Getting the rest without flooding Lidarr: which albums go first, which
//! wait, who is left out, and one service read two ways counting once.

use super::bring::{self, AlbumState, Ask, Group, LeftOut, NO_LEFT_OUT, Picked, Stray, Why};
use super::bring_tests::{EXPORT, World, later_read, queued, read_as, shoreline_arrives, world};
use crate::error::AppResult;

const RG: [&str; 3] = ["11111111-1111-1111-1111-111111111111", "22222222-2222-2222-2222-222222222222", "33333333-3333-3333-3333-333333333333"];

fn picks(w: &World) {
    let mut p = w.getter.picks.lock();
    for (title, rg) in ["Shoreline", "Static", "Ember"].iter().zip(RG) {
        p.insert(title.to_string(), Picked::Group(rg.into(), title.to_string(), Vec::new()));
    }
}

/// Shoreline is wanted for two songs, Static for one.
async fn brought() -> World {
    brought_without(LeftOut::default()).await
}

/// The same, with these artists left out from the start.
async fn brought_without(left: LeftOut) -> World {
    let w = world();
    picks(&w);
    *w.getter.left.lock() = Some(left);
    w.bring.read(w.file("export.csv", EXPORT.as_bytes())).await.unwrap();
    w
}

fn without(name: &str, mbid: Option<&str>, why: Why) -> LeftOut {
    let mut l = LeftOut::default();
    l.add(name, mbid, why);
    l
}

async fn album(w: &World, title: &str) -> bring::BringAlbum {
    w.bring.status().await.unwrap().albums.into_iter().find(|a| a.album == title).unwrap()
}

#[tokio::test]
async fn albums_wanted_for_one_song_wait_for_their_own_get() {
    let w = brought().await;
    let st = w.bring.status().await.unwrap();
    assert_eq!((st.progress.to_get, st.progress.singles), (1, 1));
    w.bring.get(Ask::Main).await.unwrap();
    for _ in 0..3 {
        w.bring.pass().await;
    }
    assert_eq!(queued(&w), ["Shoreline"], "looking again never brings the one-song ones in");
    assert_eq!(album(&w, "Static").await.group, Group::Single);
    w.bring.get(Ask::Singles).await.unwrap();
    w.bring.pass().await;
    assert_eq!(queued(&w), ["Shoreline", "Static"]);
}

#[tokio::test]
async fn a_new_one_song_album_comes_by_itself_but_the_ones_waiting_dont() {
    let w = brought().await;
    w.bring.get(Ask::Main).await.unwrap();
    w.bring.pass().await;
    later_read(&w, &format!("{EXPORT}Spark,Nova,Ember,Road Trip\n"));
    w.bring.pass().await;
    assert_eq!(queued(&w), ["Shoreline", "Ember"]);
    // One that waits is wanted for a second song now: it goes with the rest.
    later_read(&w, &format!("{EXPORT}Spark,Nova,Ember,Road Trip\nNight Bus,Echo Field,Static,Road Trip\n"));
    w.bring.pass().await;
    assert_eq!(queued(&w), ["Shoreline", "Ember", "Static"]);
}

#[tokio::test]
async fn a_saved_album_goes_with_the_first_ones() {
    let w = brought().await;
    w.db.write(|c| {
        c.execute("INSERT INTO import_albums (source, artist_fold, album_fold, artist, album, found) VALUES ('lists', 'nova', 'ember', 'Nova', 'Ember', 0)", [])?;
        Ok(())
    })
    .unwrap();
    let a = album(&w, "Ember").await;
    assert_eq!((a.group, a.saved, a.songs), (Group::Main, true, 0));
    w.bring.get(Ask::Main).await.unwrap();
    w.bring.pass().await;
    assert_eq!(queued(&w), ["Shoreline", "Ember"], "saved, though no song of it is on a list");
}

#[tokio::test]
async fn protected_and_blocked_artists_are_left_out() {
    for (why, group) in [(Why::Protected, Group::Protected), (Why::Blocked, Group::Blocked)] {
        let w = brought_without(without("Low Tide", None, why)).await;
        let st = w.bring.status().await.unwrap();
        assert_eq!((st.progress.to_get, st.progress.singles, st.progress.left_out), (0, 1, 1));
        assert_eq!(album(&w, "Shoreline").await.group, group);
        w.bring.get_everything().await.unwrap();
        w.bring.pass().await;
        assert_eq!(queued(&w), ["Static"]);
        // By name: a protected one can be asked for, a blocked one never.
        w.bring.get(Ask::These(vec![album(&w, "Shoreline").await.key])).await.unwrap();
        w.bring.pass().await;
        let want: &[&str] = if why == Why::Protected { &["Static", "Shoreline"] } else { &["Static"] };
        assert_eq!(queued(&w), want);
    }
}

/// Lidarr has a folder of its own for the artist, so what the library lacks
/// comes in and what it has is left alone.
fn beside(name: &str, mbid: &str, groups: &[&str]) -> LeftOut {
    LeftOut {
        kept: [crate::identity::fold::fold_artist(name), mbid.to_string()].map(|k| (k, crate::identity::fold::fold_artist(name))).into(),
        groups: groups.iter().map(|g| g.to_string()).collect(),
        ..Default::default()
    }
}

#[tokio::test]
async fn an_artist_with_a_folder_of_their_own_gets_what_the_library_lacks() {
    const MBID: &str = "a0000000-0000-0000-0000-00000000000a";
    let w = brought_without(without("Low Tide", Some(MBID), Why::Protected)).await;
    w.getter.credits.lock().insert("Shoreline".into(), MBID.into());
    w.bring.get_everything().await.unwrap();
    w.bring.pass().await;
    assert_eq!(queued(&w), ["Static"], "not while there's no folder apart");
    // Left out by MusicBrainz's word before too.
    w.db.write(|c| {
        c.execute("INSERT OR REPLACE INTO import_bring_albums (key, artist, album, asked_at, state) VALUES (?1, 'Low Tide', 'Shoreline', 1, 'protected')", ["low tide\u{1f}shoreline"])?;
        Ok(())
    })
    .unwrap();
    *w.getter.left.lock() = Some(beside("Low Tide", MBID, &[]));
    w.bring.pass().await;
    w.bring.pass().await;
    assert_eq!(queued(&w), ["Static", "Shoreline"], "by itself, like the rest");
}

#[tokio::test]
async fn an_album_the_library_has_some_of_is_never_got_again_beside_it() {
    const MBID: &str = "a0000000-0000-0000-0000-00000000000a";
    let w = brought_without(beside("Low Tide", MBID, &[])).await;
    w.getter.credits.lock().insert("Shoreline".into(), MBID.into());
    // One of its songs is here; the two wanted ones aren't.
    w.db.write(|c| {
        super::bring_tests::album(c, "al2", "Low Tide", "Shoreline (Deluxe)");
        super::bring_tests::song(c, "3", "al2", "Shoreline (Deluxe)", "Low Tide", "Driftwood");
        crate::identity::index::rebuild(c)?;
        Ok(())
    })
    .unwrap();
    let a = album(&w, "Shoreline").await;
    assert_eq!((a.group, a.state, a.reason.as_deref()), (Group::Protected, AlbumState::Missing, Some(bring::HAVE)));
    w.bring.get_everything().await.unwrap();
    w.bring.get(Ask::These(vec![a.key])).await.unwrap();
    w.bring.pass().await;
    assert_eq!(queued(&w), ["Static"], "not even by name");
}

/// The library has a song of `title` by `artist`, unreleased as Plex and the
/// files say it.
fn unreleased_build(w: &World, artist: &str, title: &str) {
    w.db.write(|c| {
        super::bring_tests::album(c, "al9", artist, title);
        super::bring_tests::song(c, "9", "al9", title, artist, "Early Take");
        crate::identity::index::rebuild(c)?;
        c.execute("UPDATE song_index SET unreleased = 1 WHERE track_id LIKE '%9'", [])?;
        Ok(())
    })
    .unwrap();
}

#[tokio::test]
async fn an_unfinished_version_in_the_library_counts_as_having_the_album() {
    const MBID: &str = "a0000000-0000-0000-0000-00000000000a";
    let w = brought_without(beside("Low Tide", MBID, &[])).await;
    unreleased_build(&w, "Low Tide", "Shoreline");
    let a = album(&w, "Shoreline").await;
    assert_eq!(a.reason.as_deref(), Some(bring::HAVE));
    w.bring.get_everything().await.unwrap();
    w.bring.get(Ask::These(vec![a.key])).await.unwrap();
    w.bring.pass().await;
    assert_eq!(queued(&w), ["Static"]);
}

#[tokio::test]
async fn an_album_by_two_artists_is_theirs_too() {
    const MBID: &str = "a0000000-0000-0000-0000-00000000000a";
    // The other app credits them second.
    let w = brought_without(beside("The Other One", MBID, &[])).await;
    w.db.write(|c| {
        c.execute("UPDATE import_songs SET also = '[\"The Other One\"]' WHERE album = 'Shoreline'", [])?;
        Ok(())
    })
    .unwrap();
    unreleased_build(&w, "The Other One", "Shoreline");
    assert_eq!(album(&w, "Shoreline").await.reason.as_deref(), Some(bring::HAVE));

    // The other app doesn't say, but MusicBrainz does.
    let w = brought_without(beside("The Other One", MBID, &[])).await;
    w.getter.credits.lock().insert("Shoreline".into(), MBID.into());
    unreleased_build(&w, "The Other One", "Shoreline");
    assert_eq!(album(&w, "Shoreline").await.group, Group::Main);
    w.bring.get_everything().await.unwrap();
    w.bring.pass().await;
    assert_eq!(queued(&w), ["Static"]);
    assert_eq!(album(&w, "Shoreline").await.reason.as_deref(), Some(bring::HAVE));
}

#[tokio::test]
async fn an_album_known_by_another_title_is_looked_for_by_that_too() {
    const MBID: &str = "a0000000-0000-0000-0000-00000000000a";
    let w = brought_without(beside("Low Tide", MBID, &[])).await;
    w.getter.picks.lock().insert("Shoreline".into(), Picked::Group(RG[0].into(), "The Shore Line".into(), Vec::new()));
    unreleased_build(&w, "Low Tide", "The Shore Line");
    w.bring.get_everything().await.unwrap();
    w.bring.pass().await;
    assert_eq!(queued(&w), ["Static"]);
}

#[tokio::test]
async fn an_album_that_turns_up_while_it_waits_leaves_the_queue() {
    const MBID: &str = "a0000000-0000-0000-0000-00000000000a";
    let w = brought_without(beside("Low Tide", MBID, &[])).await;
    w.bring.get_everything().await.unwrap();
    w.bring.pass().await;
    assert_eq!(queued(&w), ["Shoreline", "Static"]);
    unreleased_build(&w, "Low Tide", "Shoreline");
    w.bring.pass().await;
    assert_eq!(queued(&w), ["Static"]);
    assert_eq!(album(&w, "Shoreline").await.reason.as_deref(), Some(bring::HAVE));
}

#[tokio::test]
async fn one_that_turns_up_under_musicbrainzs_title_and_credit_leaves_the_queue_too() {
    const MBID: &str = "a0000000-0000-0000-0000-00000000000a";
    let w = brought_without(beside("The Other One", MBID, &[])).await;
    w.getter.credits.lock().insert("Shoreline".into(), MBID.into());
    w.getter.picks.lock().insert("Shoreline".into(), Picked::Group(RG[0].into(), "The Shore Line".into(), Vec::new()));
    w.bring.get_everything().await.unwrap();
    w.bring.pass().await;
    assert_eq!(queued(&w), ["The Shore Line", "Static"]);
    unreleased_build(&w, "The Other One", "The Shore Line");
    // Right before Lidarr is asked, the queue looks for itself.
    let q = w.getter.queued.lock()[0].clone();
    let left = w.getter.left.lock().clone().unwrap();
    assert!(w.db.read(move |c| left.queued_have(c, &q)).unwrap());
    w.bring.pass().await;
    assert_eq!(queued(&w), ["Static"]);
}

/// Protected, and Lidarr has no folder apart for them: asking by name is
/// for what the library lacks.
#[tokio::test]
async fn a_protected_artists_album_the_library_has_isnt_asked_for_by_name() {
    let mut left = without("Low Tide", None, Why::Protected);
    left.kept.insert("low tide".into(), "low tide".into());
    let w = brought_without(left).await;
    unreleased_build(&w, "Low Tide", "Shoreline");
    let key = album(&w, "Shoreline").await.key;
    w.bring.get(Ask::These(vec![key])).await.unwrap();
    w.bring.pass().await;
    assert!(queued(&w).is_empty());
    assert_eq!(album(&w, "Shoreline").await.reason.as_deref(), Some(bring::HAVE));
}

#[tokio::test]
async fn an_album_lidarr_was_asked_for_stays_asked_when_it_arrives() {
    const MBID: &str = "a0000000-0000-0000-0000-00000000000a";
    let w = brought_without(beside("Low Tide", MBID, &[])).await;
    w.bring.get_everything().await.unwrap();
    w.bring.pass().await;
    // Lidarr has it now, so it's off the queue.
    w.getter.queued.lock().retain(|q| q.title != "Shoreline");
    shoreline_arrives(&w.db);
    w.bring.pass().await;
    let a = album(&w, "Shoreline").await;
    assert_eq!((a.state, a.reason.as_deref()), (AlbumState::Here, None));
}

#[test]
fn what_protected_artists_have_is_known_by_release_group() {
    use crate::lidarr::modes::{ArtistMode, Mode};
    let mode = |name: &str, protected: bool| ArtistMode {
        key: name.into(),
        name: name.into(),
        artist_id: None,
        mbid: Some(format!("ID-{name}")),
        lidarr_id: None,
        lidarr_path: None,
        folder: None,
        mode: if protected { Mode::Protected } else { Mode::Managed },
        setting: Default::default(),
        auto: Mode::Protected,
        line: String::new(),
        reasons: Vec::new(),
        files: 1,
        curated_files: 1,
        excluded: true,
        beside: false,
        release_groups: vec![format!("RG-{name}")],
        titles: Vec::new(),
        songs: None,
    };
    let mut l = LeftOut::default();
    l.add_kept(&[mode("Low Tide", true), mode("Nova", false)]);
    assert!(l.kept.contains_key("low tide") && l.kept.contains_key("id-low tide"));
    assert_eq!((l.kept.len(), l.groups.len()), (2, 1));
    for x in [l.clone(), l.by_hand()] {
        assert_eq!(x.by_id("rg-low tide", ["id-low tide"]), Some(Why::Have), "by hand either");
        assert_eq!(x.by_id("rg-nova", []), None);
    }
}

#[tokio::test]
async fn an_album_the_library_has_under_another_title_is_caught_by_its_release_group() {
    const MBID: &str = "a0000000-0000-0000-0000-00000000000a";
    let left = beside("Low Tide", MBID, &["rg-shore"]);
    assert_eq!(left.by_id("RG-Shore", [MBID]), Some(Why::Have));
    assert_eq!(left.by_id("rg-shore", ["someone"]), Some(Why::Have));
    assert_eq!(left.by_id("rg-new", [MBID]), None);
    let mut l = left.clone();
    l.add("", Some("rg-new"), Why::Blocked);
    assert_eq!(l.by_id("rg-new", [MBID]), Some(Why::Blocked), "an album on the exclusion list by itself");
    let w = brought_without(left).await;
    w.db.write(|c| {
        c.execute("INSERT INTO import_bring_albums (key, artist, album, asked_at, state) VALUES (?1, 'Low Tide', 'Shoreline', 1, 'have')", ["low tide\u{1f}shoreline"])?;
        Ok(())
    })
    .unwrap();
    w.bring.get_everything().await.unwrap();
    w.bring.pass().await;
    assert_eq!(queued(&w), ["Static"]);
    let a = album(&w, "Shoreline").await;
    assert_eq!((a.group, a.reason.as_deref()), (Group::Protected, Some(bring::HAVE)));
}

#[tokio::test]
async fn an_artist_protected_a_moment_ago_is_left_out() {
    let w = brought().await;
    assert_eq!(album(&w, "Shoreline").await.group, Group::Main);
    *w.getter.left.lock() = Some(without("Low Tide", None, Why::Protected));
    w.bring.get_everything().await.unwrap();
    w.bring.pass().await;
    assert_eq!(queued(&w), ["Static"]);
    assert_eq!(album(&w, "Shoreline").await.group, Group::Protected);
}

#[tokio::test]
async fn an_artist_going_by_another_name_is_caught_by_id() {
    const MBID: &str = "a0000000-0000-0000-0000-00000000000A";
    let w = brought_without(without("The Tide", Some(MBID), Why::Protected)).await;
    w.getter.credits.lock().insert("Shoreline".into(), MBID.to_lowercase());
    assert_eq!(album(&w, "Shoreline").await.group, Group::Main, "the name alone doesn't say");
    w.bring.get(Ask::Main).await.unwrap();
    for _ in 0..2 {
        w.bring.pass().await;
    }
    assert!(queued(&w).is_empty());
    let a = album(&w, "Shoreline").await;
    assert_eq!((a.group, a.state), (Group::Protected, AlbumState::Missing));
    // Their own Get still works.
    w.bring.get(Ask::These(vec![a.key])).await.unwrap();
    w.bring.pass().await;
    assert_eq!(queued(&w), ["Shoreline"]);
}

#[tokio::test]
async fn nothing_is_asked_for_while_its_not_known_who_to_leave_out() {
    let w = world();
    picks(&w);
    *w.getter.left.lock() = None;
    w.bring.read(w.file("export.csv", EXPORT.as_bytes())).await.unwrap();
    assert_eq!(w.bring.get(Ask::Main).await.unwrap_err().message(), NO_LEFT_OUT);
    w.bring.pass().await;
    assert!(queued(&w).is_empty());
    assert_eq!(w.bring.status().await.unwrap().progress.to_get, 1, "still there to get");
    *w.getter.left.lock() = Some(LeftOut::default());
    w.bring.get(Ask::Main).await.unwrap();
    w.bring.pass().await;
    assert_eq!(queued(&w), ["Shoreline"]);
}

#[tokio::test]
async fn an_album_whose_songs_came_another_way_isnt_got() {
    let w = brought().await;
    w.bring.get_everything().await.unwrap();
    w.bring.pick_pending().await.unwrap();
    assert_eq!(queued(&w), ["Shoreline", "Static"]);
    // Ghost Town turns up on a compilation.
    w.db.write(|c| {
        super::bring_tests::album(c, "al9", "Echo Field", "Best Of");
        super::bring_tests::song(c, "9", "al9", "Best Of", "Echo Field", "Ghost Town");
        crate::identity::index::rebuild(c)?;
        Ok(())
    })
    .unwrap();
    w.bring.pass().await;
    assert_eq!(queued(&w), ["Shoreline"]);
    assert!(!w.bring.status().await.unwrap().albums.iter().any(|a| a.album == "Static"));
}

#[tokio::test]
async fn an_album_that_arrived_stays_as_here() {
    let w = brought().await;
    w.bring.get(Ask::Main).await.unwrap();
    w.bring.pass().await;
    shoreline_arrives(&w.db);
    w.bring.pass().await;
    assert_eq!(album(&w, "Shoreline").await.state, AlbumState::Here);
}

#[tokio::test]
async fn an_album_that_fell_off_the_queue_goes_on_again_unless_the_user_took_it_off() {
    let w = brought().await;
    w.bring.get(Ask::Main).await.unwrap();
    w.bring.pass().await;
    // Listed in practice mode, or lost: never asked for.
    w.getter.queued.lock().clear();
    w.getter.strays.lock().insert(RG[0].into(), Stray::Lost);
    w.bring.pass().await;
    assert_eq!(queued(&w), ["Shoreline"]);
    w.getter.queued.lock().clear();
    w.getter.strays.lock().insert(RG[0].into(), Stray::TakenOff);
    w.bring.pass().await;
    w.bring.pass().await;
    assert!(queued(&w).is_empty());
    assert_eq!(album(&w, "Shoreline").await.state, AlbumState::Missing);
    // Get asks for it again.
    w.getter.strays.lock().clear();
    w.bring.get(Ask::Main).await.unwrap();
    w.bring.pass().await;
    assert_eq!(queued(&w), ["Shoreline"]);
}

#[tokio::test]
async fn a_refusal_is_kept_after_its_let_go_of_on_the_queue() {
    let w = brought().await;
    w.bring.get(Ask::Main).await.unwrap();
    w.bring.pass().await;
    w.getter.refused.lock().insert(RG[0].into(), "Lidarr doesn't know this album.".into());
    w.bring.pass().await;
    w.getter.refused.lock().clear();
    let a = album(&w, "Shoreline").await;
    assert_eq!(a.state, AlbumState::NotFound);
    assert!(a.reason.unwrap().contains("doesn't know this album"));
}

#[tokio::test]
async fn protecting_an_artist_takes_their_albums_off_the_queue() {
    let w = brought().await;
    w.bring.get_everything().await.unwrap();
    w.bring.pass().await;
    assert_eq!(queued(&w), ["Shoreline", "Static"]);
    *w.getter.left.lock() = Some(without("Low Tide", None, Why::Protected));
    w.bring.pass().await;
    assert_eq!(queued(&w), ["Static"], "the other one is picked again and stays");
    let a = album(&w, "Shoreline").await;
    assert_eq!((a.group, a.state), (Group::Protected, AlbumState::Missing));
    // Asked for by name, it stays on through a later change.
    w.bring.get(Ask::These(vec![a.key])).await.unwrap();
    w.bring.pass().await;
    let mut both = without("Low Tide", None, Why::Protected);
    both.add("Nova", None, Why::Blocked);
    *w.getter.left.lock() = Some(both);
    w.bring.pass().await;
    let mut q = queued(&w);
    q.sort();
    assert_eq!(q, ["Shoreline", "Static"]);
}

#[tokio::test]
async fn an_artist_protected_a_second_time_comes_off_the_queue_again() {
    const MBID: &str = "a0000000-0000-0000-0000-00000000000a";
    let w = brought().await;
    w.getter.credits.lock().insert("Shoreline".into(), MBID.into());
    // Known by another name, so only the id tells.
    let protected = without("The Tide", Some(MBID), Why::Protected);
    w.bring.get(Ask::Main).await.unwrap();
    w.bring.pass().await;
    for _ in 0..2 {
        assert_eq!(queued(&w), ["Shoreline"]);
        *w.getter.left.lock() = Some(protected.clone());
        w.bring.pass().await;
        assert!(queued(&w).is_empty());
        assert_eq!(album(&w, "Shoreline").await.group, Group::Protected);
        *w.getter.left.lock() = Some(LeftOut::default());
        w.bring.get(Ask::Main).await.unwrap();
        w.bring.pass().await;
    }
}

#[tokio::test]
async fn an_album_asked_for_by_name_stays_for_a_protected_artist_not_a_blocked_one() {
    for (why, want) in [(Why::Protected, 1), (Why::Blocked, 0)] {
        let w = brought().await;
        w.bring.get(Ask::These(vec![album(&w, "Shoreline").await.key])).await.unwrap();
        w.bring.pass().await;
        assert_eq!(queued(&w), ["Shoreline"]);
        *w.getter.left.lock() = Some(without("Low Tide", None, why));
        for _ in 0..3 {
            w.bring.pass().await;
        }
        assert_eq!(queued(&w).len(), want, "{why:?}");
    }
}

#[tokio::test]
async fn the_queue_stays_when_its_not_known_who_to_leave_out() {
    let w = brought().await;
    w.bring.get(Ask::Main).await.unwrap();
    w.bring.pass().await;
    *w.getter.left.lock() = None;
    w.bring.pass().await;
    assert_eq!(queued(&w), ["Shoreline"]);
    assert_eq!(album(&w, "Shoreline").await.state, AlbumState::Asked);
}

/// Rows from before protected artists were left out: one waiting to be
/// picked, one that isn't on the queue any more.
#[tokio::test]
async fn albums_an_older_version_asked_for_arent_asked_for_again_by_themselves() {
    let w = brought_without(without("Low Tide", None, Why::Protected)).await;
    let (shoreline, fallen) = (album(&w, "Shoreline").await.key, album(&w, "Static").await.key);
    w.db.write(|c| {
        let mut st = c.prepare("INSERT INTO import_bring_albums (key, artist, album, asked_at, state, release_group_id) VALUES (?1, ?2, ?3, 1, ?4, ?5)")?;
        st.execute(rusqlite::params![shoreline, "Low Tide", "Shoreline", "picking", None::<String>])?;
        st.execute(rusqlite::params![fallen, "Echo Field", "Static", "asked", RG[1]])?;
        Ok(())
    })
    .unwrap();
    w.getter.strays.lock().insert(RG[1].into(), Stray::Lost);
    for _ in 0..3 {
        w.bring.pass().await;
    }
    assert!(queued(&w).is_empty(), "{:?}", queued(&w));
    assert_eq!(album(&w, "Shoreline").await.group, Group::Protected);
    assert_eq!(album(&w, "Static").await.state, AlbumState::Missing, "taken off or only listed: it waits for Get");
}

// ------------------------------------------------------------------ one service, two ways in

#[tokio::test]
async fn likes_sent_from_the_download_stay_sent_until_the_account_has_its_own() {
    let w = world();
    read_as(&w, "streaming", EXPORT);
    w.bring.pass().await;
    let sent = w.server.liked.lock().len();
    assert!(sent > 0);
    // An account that can't say what's liked yet. The user may have unliked
    // some of these since, so none goes again.
    read_as(&w, "streaming-account", "Track name,Artist name,Album,Playlist name\nGhost Town,Echo Field,Static,Road Trip\n");
    w.bring.pass().await;
    read_as(&w, "streaming", EXPORT);
    w.bring.pass().await;
    assert_eq!(w.db.read(bring::liking).unwrap().len(), 2);
    assert_eq!(w.server.liked.lock().len(), sent);
    // Its own likes come.
    read_as(&w, "streaming-account", EXPORT);
    w.bring.pass().await;
    assert_eq!(w.db.read(bring::liking).unwrap(), ["streaming-account"]);
    assert_eq!(w.server.liked.lock().len(), sent);
    // Later they're all gone from the account. The download's don't come back.
    w.db.write(|c| Ok(c.execute("DELETE FROM import_likes WHERE source = 'streaming-account'", [])?)).unwrap();
    w.bring.pass().await;
    assert_eq!(w.db.read(bring::liking).unwrap(), ["streaming-account"]);
    assert_eq!((w.server.liked.lock().len(), w.summary().liked.total), (sent, 0));
}

#[tokio::test]
async fn a_playlist_the_account_shows_later_isnt_made_a_second_time() {
    let w = world();
    read_as(&w, "streaming", EXPORT);
    read_as(&w, "streaming-account", "Track name,Artist name,Album,Playlist name\nBloom,The Paper Kites,Lights Out,Quiet\n");
    w.bring.pass().await;
    assert_eq!(w.server.made.lock().len(), 2);
    // The account's own read, not brought over again.
    let input = super::files::read_input(&w.file("account.csv", EXPORT.as_bytes())).unwrap();
    let (_, parsed) = super::sources::detect(&input).unwrap();
    let prepared = w.db.read(|c| super::store::prepare(c, "streaming-account", parsed, w.db.source_ranks())).unwrap();
    w.db.write(|c| super::store::write(c, "streaming-account", None, prepared, false, 4_000_000)).unwrap();
    w.bring.pass().await;
    assert_eq!(w.server.made.lock().len(), 2, "{:?}", w.server.made.lock());
}

fn targets(w: &World) -> Vec<String> {
    w.db.read(|c| -> AppResult<Vec<String>> {
        let mut st = c.prepare("SELECT target FROM import_bring_lists ORDER BY target")?;
        Ok(st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
    })
    .unwrap()
}

#[tokio::test]
async fn an_account_and_its_data_download_are_one_library() {
    for [first, second] in [["streaming", "streaming-account"], ["streaming-account", "streaming"]] {
        let w = world();
        picks(&w);
        read_as(&w, first, EXPORT);
        w.bring.pass().await;
        assert_eq!(w.server.made.lock().len(), 1);
        let one = w.summary();
        // The second has the same and a playlist of its own.
        read_as(&w, second, &format!("{EXPORT}Bloom,The Paper Kites,Lights Out,Quiet\n"));
        w.bring.pass().await;
        let names: Vec<String> = w.server.made.lock().iter().map(|m| m.0.clone()).collect();
        assert_eq!(names, ["Road Trip", "Quiet"], "{first} then {second}: no playlist made twice");
        let both = w.summary();
        assert_eq!((both.liked, both.missing_songs, both.missing_albums), (one.liked, one.missing_songs, one.missing_albums), "nothing counts twice");
        assert_eq!(both.playlists, 2);
        assert_eq!(album(&w, "Static").await.group, Group::Single, "one song, though two reads want it");
        assert!(targets(&w).contains(&"pl:streaming-account:road trip".to_string()), "{:?}", targets(&w));
    }
}

#[tokio::test]
async fn an_old_download_doesnt_keep_what_left_the_account() {
    let w = world();
    read_as(&w, "streaming", EXPORT);
    read_as(&w, "streaming-account", EXPORT);
    assert_eq!(w.db.read(bring::liking).unwrap(), ["streaming-account"]);
    // Forgetting the account goes back to the download, and makes nothing twice.
    w.bring.pass().await;
    w.db.write(|c| super::store::forget(c, "streaming-account")).unwrap();
    assert_eq!(w.db.read(bring::liking).unwrap(), ["streaming"]);
    w.bring.pass().await;
    assert_eq!(w.server.made.lock().len(), 1);
}

#[tokio::test]
async fn the_numbers_say_how_much_of_each_kind_is_here() {
    let w = brought().await;
    w.db.write(|c| {
        for (artist, al, found) in [("Nova", "Ember", 0), ("The Paper Kites", "Lights Out", 1)] {
            c.execute(
                "INSERT INTO import_albums (source, artist_fold, album_fold, artist, album, found) VALUES ('lists', lower(?1), lower(?2), ?1, ?2, ?3)",
                rusqlite::params![artist, al, found],
            )?;
        }
        Ok(())
    })
    .unwrap();
    let s = w.summary();
    assert_eq!((s.liked.found, s.liked.total), (2, 4));
    assert_eq!((s.listed.found, s.listed.total), (1, 3));
    assert_eq!((s.saved.found, s.saved.total), (1, 2));
    assert_eq!((s.plays, s.plays_since), (0, None));
}
