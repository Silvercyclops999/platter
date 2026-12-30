use std::sync::Arc;

use super::*;
use crate::db::DbHandle;
use crate::db::fake::{self, FakeSource};
use crate::db::source::LibrarySource;

/// A page of a list with a signal, `room` rows to a page.
fn page(c: &Connection, which: &CarList, liked_min: f64, page: usize, room: usize) -> AppResult<Vec<CarItem>> {
    super::page(c, which, &View { liked_min, room, offline: None }, page)
}

/// A list's first page in a car with plenty of room.
fn list(c: &Connection, which: &CarList, liked_min: f64) -> AppResult<Vec<CarItem>> {
    page(c, which, liked_min, 0, LIST_MAX)
}

/// Home's rows in one list (covers as plain rows).
fn home(c: &Connection) -> AppResult<Vec<CarItem>> {
    let rows = home_sections(c, LIST_MAX)?.into_iter().flat_map(|s| s.rows);
    Ok(rows
        .flat_map(|r| match r {
            CarRow::Item(i) => vec![i],
            CarRow::Covers { items, .. } => items,
        })
        .collect())
}

fn titles(rows: &[CarItem]) -> Vec<&str> {
    rows.iter().map(|r| r.title.as_str()).collect()
}

async fn synced(artists: usize, albums_per: usize) -> (DbHandle, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = DbHandle::open(dir.path().join("library.db")).unwrap();
    let src = Arc::new(FakeSource::new(fake::generated(artists, albums_per, 3)));
    db.sync_once(src as Arc<dyn LibrarySource>, true).await.unwrap();
    (db, dir)
}

#[tokio::test]
async fn library_lists_play_what_they_show_and_stay_short() {
    let (db, _dir) = synced(30, 5).await;
    let all = db.read(|c| page(c, &CarList::Albums, 10.0, 0, 500)).unwrap();
    assert!(all.len() <= LIST_MAX, "150 albums never make a list longer than our limit");
    let CarAction::Turn { page: first, .. } = all[0].action else { panic!("150 albums open on their letters") };
    let albums = db.read(|c| page(c, &CarList::Albums, 10.0, first, 500)).unwrap();
    assert_eq!(albums[0].title, "All letters");
    let albums: Vec<_> = albums.iter().filter(|a| !matches!(a.action, CarAction::Turn { .. })).collect();
    assert!(!albums.is_empty());
    for a in albums {
        assert!(!a.title.is_empty());
        assert!(a.subtitle.as_deref().is_some_and(|s| !s.is_empty()), "albums say who made them");
        assert!(matches!(&a.action, CarAction::Open(CarList::Songs { kind: ContextKind::Album, .. })), "an album opens to its songs");
    }
    let artists = db.read(|c| list(c, &CarList::Artists, 10.0)).unwrap();
    assert_eq!(artists.len(), 30);
    assert!(artists.iter().all(|a| matches!(&a.action, CarAction::Open(CarList::Artist { id, name }) if !id.is_empty() && *name == a.title)));
    let names: Vec<&str> = artists.iter().map(|a| a.title.as_str()).collect();
    let mut sorted = names.clone();
    sorted.sort_by_key(|n| n.to_lowercase());
    assert_eq!(names, sorted, "artists A to Z");
    let added = db.read(|c| list(c, &CarList::RecentlyAdded, 10.0)).unwrap();
    assert_eq!(added.len(), LIST_MAX);
}

#[tokio::test]
async fn an_empty_library_gives_empty_lists_not_errors() {
    let dir = tempfile::tempdir().unwrap();
    let db = DbHandle::open(dir.path().join("library.db")).unwrap();
    for which in [CarList::RecentlyPlayed, CarList::RecentlyAdded, CarList::Playlists, CarList::Albums, CarList::Artists] {
        assert!(db.read(|c| list(c, &which, 10.0)).unwrap().is_empty(), "{which:?}");
    }
    // With no songs there's nothing to shuffle; likes and the shelves stay.
    let home = db.read(home).unwrap();
    let titles: Vec<_> = home.iter().map(|i| i.title.as_str()).collect();
    assert_eq!(titles, ["Liked songs", "Recently played", "Recently added"]);
}

#[tokio::test]
async fn home_opens_on_shuffle_and_likes_then_what_you_played_then_mixes() {
    let (db, _dir) = synced(4, 3).await;
    db.write(|c| {
        c.execute_batch("UPDATE albums SET last_viewed_at = 1000 + rowid, view_count = 1")?;
        Ok(())
    })
    .unwrap();
    let sections = db.read(|c| home_sections(c, LIST_MAX)).unwrap();
    let CarRow::Item(shuffle) = &sections[0].rows[0] else { panic!("a row first") };
    assert_eq!(shuffle.title, "Shuffle my library");
    assert_eq!(shuffle.action, CarAction::ShuffleLibrary, "the songs are drawn when it's picked");
    let CarRow::Item(liked) = &sections[0].rows[1] else { panic!("a row second") };
    assert_eq!(liked.title, "Liked songs");
    let ctx = db.read(shuffle_library_context).unwrap();
    assert_eq!(ctx.track_ids.as_ref().map(Vec::len), Some(4 * 3 * 3), "every song (under the cap)");
    let CarRow::Covers { title, items } = &sections[1].rows[0] else { panic!("covers second: {:?}", sections[1]) };
    assert_eq!(title, "Jump back in");
    assert!(!items.is_empty() && items.len() <= COVERS_MAX);
    assert!(items.iter().all(|i| matches!(&i.action, CarAction::Open(CarList::Songs { .. }))), "a cover opens its songs");
    assert_eq!(sections.last().unwrap().header.as_deref(), Some("More"));
}

#[tokio::test]
async fn shuffle_my_library_starts_with_at_most_the_cap() {
    let (db, _dir) = synced(40, 5).await;
    let ctx = db.read(shuffle_library_context).unwrap();
    assert_eq!(ctx.track_ids.as_ref().map(Vec::len), Some(SHUFFLE_MAX));
}

#[test]
fn library_tab_starts_with_liked_songs_then_the_shelves() {
    let tab = library(false);
    assert_eq!(tab[0].title, "Liked songs");
    assert!(opens(&tab[0].action, ContextKind::Liked, "liked"));
    let opens: Vec<_> = tab[1..].iter().map(|i| i.title.as_str()).collect();
    assert_eq!(opens, ["Playlists", "Albums", "Artists"]);
    let searches = library(true);
    assert_eq!((searches[0].title.as_str(), &searches[0].action), ("Search", &CarAction::Search));
    assert_eq!(searches[1..], tab, "a car that can't search shows the rest");
}

#[tokio::test]
async fn radio_offers_stations_from_whats_playing_then_albums() {
    let (db, _dir) = synced(3, 2).await;
    let picks = db.read(|c| RadioPicks::draw(c, None)).unwrap();
    assert!(!picks.is_empty());
    let none = db.read(|c| radio(c, None, &picks)).unwrap();
    assert_eq!(titles(&none), ["A random album"], "while nothing plays (nothing is old, or played, yet)");
    assert_eq!(none, db.read(|c| radio(c, None, &picks)).unwrap(), "the same album until it's picked again");
    let playing = Playing { track_id: "t1".into(), title: "Song".into(), artist_id: "a1".into(), artist: "Band".into() };
    let with = db.read(|c| radio(c, Some(&playing), &picks)).unwrap();
    assert_eq!(with[0].title, "Radio from Song");
    assert!(matches!(&with[0].action, CarAction::Play(p) if p.kind == ContextKind::Radio && p.id.as_deref() == Some("track:t1")));
    assert!(matches!(&with[1].action, CarAction::Play(p) if p.id.as_deref() == Some("artist:a1")));
}

#[tokio::test]
async fn radio_has_stations_for_the_artists_you_play_most() {
    let (db, _dir) = synced(7, 1).await;
    let ids: Vec<(String, String)> = db
        .write(|c| {
            c.execute_batch("UPDATE artists SET mbid = NULL, view_count = 100 - rowid")?;
            let mut st = c.prepare("SELECT id, title FROM artists ORDER BY view_count DESC")?;
            Ok(st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap();
    let playing = Playing { track_id: "t1".into(), title: "Song".into(), artist_id: ids[1].0.clone(), artist: ids[1].1.clone() };
    let rows = db.read(|c| radio(c, Some(&playing), &RadioPicks::default())).unwrap();
    let theirs: Vec<String> = [1, 0, 2, 3, 4].iter().map(|i| format!("{} radio", ids[*i].1)).collect();
    assert_eq!(titles(&rows)[1..], theirs, "the playing artist first, and only once");
}

#[tokio::test]
async fn radio_with_no_signal_offers_an_album_on_the_phone() {
    let (db, _dir) = synced(3, 3).await;
    let id: String = db.read(|c| Ok(c.query_row("SELECT id FROM albums ORDER BY id DESC LIMIT 1", [], |r| r.get(0))?)).unwrap();
    let kept = Kept { items: [(ItemKind::Album, id.clone())].into(), ..Kept::default() };
    let picks = db.read(|c| RadioPicks::draw(c, Some(&kept))).unwrap();
    let rows = offline_rows(db.read(|c| radio(c, None, &picks)).unwrap(), &kept, true);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].action, play(ContextKind::Album, &id));
    assert!(db.read(|c| RadioPicks::draw(c, Some(&Kept::default()))).unwrap().is_empty());
}

#[tokio::test]
async fn downloaded_is_empty_with_nothing_kept() {
    let (db, _dir) = synced(2, 2).await;
    assert!(db.read(|c| downloaded(c, LIST_MAX)).unwrap().is_empty());
}

#[tokio::test]
async fn an_artist_opens_popular_then_their_albums_newest_first() {
    let (db, _dir) = synced(3, 4).await;
    let artists = db.read(|c| list(c, &CarList::Artists, 10.0)).unwrap();
    let CarAction::Open(which) = &artists[0].action else { panic!("artists open a list") };
    let CarList::Artist { id, .. } = which else { panic!("an artist's list") };
    assert_eq!(which.title(), artists[0].title, "the list is titled with the artist's name");
    let rows = db.read(|c| list(c, which, 10.0)).unwrap();
    assert_eq!(rows.len(), 5, "Popular and four albums");
    assert_eq!(rows[0].title, "Popular");
    assert!(matches!(&rows[0].action, CarAction::Play(p) if p.kind == ContextKind::Artist && p.id.as_ref() == Some(id)));
    let mut own = db.read(|c| queries::artist_albums(c, id, LIST_MAX)).unwrap();
    own.sort_by_key(|a| std::cmp::Reverse(a.year));
    for (row, album) in rows[1..].iter().zip(&own) {
        assert_eq!(row.title, album.title);
        assert!(opens(&row.action, ContextKind::Album, &album.id));
    }
}

/// Every page of an artist's list for a car showing `room` rows, turning
/// with the Older releases rows from the first.
fn artist_pages(db: &crate::db::DbHandle, which: &CarList, room: usize) -> Vec<Vec<CarItem>> {
    let mut pages = vec![db.read(|c| page(c, which, 10.0, 0, room)).unwrap()];
    while let Some(CarAction::Turn { list, page: next, room: laid }) = pages.last().unwrap().last().map(|r| r.action.clone()) {
        assert_eq!(&list, which, "a page turns to the same artist");
        assert_eq!(next, pages.len(), "Older releases turns to the next page");
        assert_eq!(laid, room.clamp(LIST_SHORT, LIST_MAX), "a turn carries the room its pages were laid out for");
        pages.push(db.read(|c| page(c, which, 10.0, next, room)).unwrap());
        assert!(pages.len() < 100, "the pages end");
    }
    pages
}

fn first_artist(db: &crate::db::DbHandle) -> CarList {
    let artists = db.read(|c| list(c, &CarList::Artists, 10.0)).unwrap();
    let CarAction::Open(which) = artists[0].action.clone() else { panic!("artists open a list") };
    which
}

#[tokio::test]
async fn a_car_that_shows_twelve_rows_pages_through_every_release_once() {
    let (db, _dir) = synced(1, 40).await;
    let which = first_artist(&db);
    let CarList::Artist { id, .. } = &which else { panic!("an artist's list") };
    let pages = artist_pages(&db, &which, LIST_SHORT);
    assert_eq!(pages.len(), 4, "10 on the first page, then 10, 10 and 10");
    let mut seen = Vec::new();
    for (n, rows) in pages.iter().enumerate() {
        assert!(rows.len() <= LIST_SHORT, "page {n} fits the car: {}", rows.len());
        if n == 0 {
            assert_eq!(rows[0].title, "Popular");
        } else {
            assert_eq!(rows[0].title, "Newer releases");
            assert!(matches!(&rows[0].action, CarAction::Turn { page, .. } if *page == n - 1), "Newer turns back a page");
        }
        let last = n + 1 == pages.len();
        let albums = if last { &rows[1..] } else { &rows[1..rows.len() - 1] };
        if !last {
            let older = rows.last().unwrap();
            assert_eq!(older.title, "Older releases");
            assert_eq!(older.subtitle.as_deref(), Some(format!("{} more", 40 - 10 * (n + 1)).as_str()));
        }
        for r in albums {
            let CarAction::Open(CarList::Songs { kind: ContextKind::Album, id, .. }) = &r.action else { panic!("{} opens its songs", r.title) };
            seen.push(id.clone());
        }
    }
    let mut own: Vec<_> = db.read(|c| queries::artist_albums(c, id, LIST_MAX)).unwrap();
    own.sort_by_key(|a| std::cmp::Reverse(a.year));
    let own: Vec<String> = own.into_iter().map(|a| a.id).collect();
    assert_eq!(seen, own, "every release once, newest first, across the pages");
}

#[tokio::test]
async fn an_artist_list_fills_a_roomy_car_and_turns_the_page_past_it() {
    let (db, _dir) = synced(1, 150).await;
    let which = first_artist(&db);
    let rows = db.read(|c| list(c, &which, 10.0)).unwrap();
    assert_eq!(rows.len(), LIST_MAX, "Popular, 98 releases and Older releases");
    assert_eq!(rows.last().unwrap().subtitle.as_deref(), Some("52 more"));
    let pages = artist_pages(&db, &which, LIST_MAX);
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[1].len(), 53, "Newer releases and the last 52");
    let none = db.read(|c| list(c, &CarList::Artist { id: "nobody".into(), name: "Nobody".into() }, 10.0)).unwrap();
    assert_eq!(none.len(), 1, "an artist with nothing here is just Popular");
    assert_eq!(none[0].title, "Popular");
}

#[tokio::test]
async fn one_page_when_it_fits_and_two_when_one_more_does_not() {
    let (db, _dir) = synced(1, 11).await;
    let pages = artist_pages(&db, &first_artist(&db), LIST_SHORT);
    assert_eq!(pages.len(), 1, "Popular and 11 releases fill 12 rows");
    assert_eq!(pages[0].len(), 12);
    assert!(pages[0].iter().all(|r| !matches!(r.action, CarAction::Turn { .. })));
    let (db, _dir) = synced(1, 12).await;
    let pages = artist_pages(&db, &first_artist(&db), LIST_SHORT);
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0].len(), 12, "Popular, 10 releases, Older releases");
    assert_eq!(pages[1].len(), 3, "Newer releases and the last 2");
}

#[tokio::test]
async fn a_car_reporting_odd_room_still_gets_a_usable_list() {
    let (db, _dir) = synced(1, 300).await;
    let which = first_artist(&db);
    // A car that says it has no room, or one row, gets the fewest any car shows.
    for room in [0, 1, 2] {
        let rows = db.read(|c| page(c, &which, 10.0, 0, room)).unwrap();
        assert_eq!(rows.len(), LIST_SHORT, "room {room}");
        assert_eq!(rows.last().unwrap().title, "Older releases");
    }
    // A car with room for 500 still gets no more than our own limit.
    let rows = db.read(|c| page(c, &which, 10.0, 0, 500)).unwrap();
    assert_eq!(rows.len(), LIST_MAX);
}

#[tokio::test]
async fn a_page_past_the_end_shows_the_last_page() {
    // The library shrank, or the car gave more room, between two turns.
    let (db, _dir) = synced(1, 15).await;
    let which = first_artist(&db);
    let rows = db.read(|c| page(c, &which, 10.0, 7, LIST_SHORT)).unwrap();
    assert_eq!(rows[0].title, "Newer releases");
    assert!(matches!(&rows[0].action, CarAction::Turn { page: 0, .. }));
    assert_eq!(rows.len(), 6, "Newer releases and the last 5");
    let roomy = db.read(|c| page(c, &which, 10.0, 1, LIST_MAX)).unwrap();
    assert_eq!(roomy[0].title, "Popular", "with room for everything there's one page");
    assert_eq!(roomy.len(), 16);
}

#[test]
fn releases_sort_newest_first_with_unreleased_and_undated_last() {
    use crate::db::fake::{album, artist};
    use crate::model::ReleaseSection;
    let ar = artist("1", "A");
    let mut demo = album("d", "Demo", &ar, 2024, Some("album"), &["Demo"]);
    demo.section = ReleaseSection::Demos;
    let mut leak = album("u", "Leak", &ar, 2025, Some("album"), &[]);
    leak.section = ReleaseSection::Unreleased;
    let mut undated = album("n", "Undated", &ar, 2000, Some("album"), &[]);
    undated.year = None;
    let mut albums = vec![
        album("o", "Old", &ar, 1999, Some("album"), &[]),
        demo,
        undated,
        album("s", "Single", &ar, 2021, Some("single"), &[]),
        leak,
        album("a", "Album", &ar, 2019, Some("album"), &[]),
    ];
    sort_newest_first(&mut albums);
    let order: Vec<&str> = albums.iter().map(|a| a.title.as_str()).collect();
    assert_eq!(order, ["Single", "Album", "Old", "Undated", "Leak", "Demo"]);
}

#[test]
fn names_file_under_their_first_letter_without_accents() {
    assert_eq!(filing("Abba").0, 'A');
    assert_eq!(filing("élan").0, 'E');
    assert_eq!(filing("\u{201c}Heroes\u{201d}").0, 'H', "quotes are skipped");
    assert_eq!(filing("2Pac").0, '#');
    assert_eq!(filing("坂本龍一").0, '#');
    assert_eq!(filing("").0, '#', "a blank name still files somewhere");
    assert_eq!(filing("\u{c5}ngel").1, "angel", "sorted without accents or case");
    assert_eq!(filing("'Til Dawn").1, "til dawn", "nor what comes before the first letter");
}

fn rows_titled(names: &[&str]) -> Vec<((char, String), CarItem)> {
    names.iter().map(|n| (filing(n), info(n, None))).collect()
}

#[test]
fn a_short_a_to_z_list_is_one_list() {
    let rows = a_to_z(&CarList::Albums, rows_titled(&["b", "1999", "a", "c"]), ("album", "albums"), 0, LIST_SHORT);
    let titles: Vec<&str> = rows.iter().map(|r| r.title.as_str()).collect();
    assert_eq!(titles, ["a", "b", "c", "1999"], "A to Z, then # last");
}

/// A fake library of `per` names under each of `letters`.
fn names(letters: &str, per: usize) -> Vec<String> {
    letters.chars().flat_map(|l| (0..per).map(move |i| format!("{l}{i:03}"))).collect()
}

#[test]
fn a_long_a_to_z_list_opens_on_its_letters_and_reaches_every_name_once() {
    let all = names("ABCDEFGHIJKLMNOPQRSTUVWXYZ1", 9);
    let refs: Vec<&str> = all.iter().map(String::as_str).collect();
    let page_of = |p| a_to_z(&CarList::Artists, rows_titled(&refs), ("artist", "artists"), p, LIST_SHORT);
    let index = page_of(0);
    assert!(index.len() <= LIST_SHORT, "letters fit the car: {}", index.len());
    assert_eq!(index[0].title, "A to C");
    assert_eq!(index[0].subtitle.as_deref(), Some("27 artists"));
    assert!(index.last().unwrap().title.ends_with("and #"), "{}", index.last().unwrap().title);
    let mut seen = Vec::new();
    for row in &index {
        let CarAction::Turn { page: mut p, .. } = row.action else { panic!("a run of letters turns the page") };
        loop {
            let rows = page_of(p);
            assert!(rows.len() <= LIST_SHORT);
            assert_eq!(rows[0].title, "All letters");
            assert!(matches!(rows[0].action, CarAction::Turn { page: 0, .. }));
            match &rows.last().unwrap().action {
                CarAction::Turn { page: next, .. } if rows.last().unwrap().title == "More" => {
                    seen.extend(rows[1..rows.len() - 1].iter().map(|r| r.title.clone()));
                    assert_eq!(*next, p + 1);
                    p = *next;
                }
                _ => {
                    seen.extend(rows[1..].iter().map(|r| r.title.clone()));
                    break;
                }
            }
        }
    }
    assert_eq!(seen, all, "every name once, A to Z then #");
}

#[test]
fn every_letter_gets_its_own_row_when_there_is_room() {
    let all = names("ABC", 50);
    let refs: Vec<&str> = all.iter().map(String::as_str).collect();
    let index = a_to_z(&CarList::Albums, rows_titled(&refs), ("album", "albums"), 0, LIST_MAX);
    let titles: Vec<&str> = index.iter().map(|r| r.title.as_str()).collect();
    assert_eq!(titles, ["A", "B", "C"]);
    let a = a_to_z(&CarList::Albums, rows_titled(&refs), ("album", "albums"), 1, LIST_MAX);
    assert_eq!(a.len(), 51, "All letters and the 50 under A");
    let more = a_to_z(&CarList::Albums, rows_titled(&refs), ("album", "albums"), 1, LIST_SHORT);
    assert_eq!(more.last().unwrap().subtitle.as_deref(), Some("40 more albums in A"));
}

#[test]
fn accented_names_sort_among_the_rest_of_their_letter() {
    let rows = a_to_z(&CarList::Albums, rows_titled(&["Avalon", "\u{c5}ngel", "abba"]), ("album", "albums"), 0, LIST_SHORT);
    let titles: Vec<&str> = rows.iter().map(|r| r.title.as_str()).collect();
    assert_eq!(titles, ["abba", "\u{c5}ngel", "Avalon"]);
}

#[test]
fn a_big_letter_does_not_swallow_a_small_one() {
    // 5 under A, 400 under B, one under each of C to Z and #.
    let mut all = names("A", 5);
    all.extend(names("B", 400));
    all.extend(names("CDEFGHIJKLMNOPQRSTUVWXYZ1", 1));
    let refs: Vec<&str> = all.iter().map(String::as_str).collect();
    let index = a_to_z(&CarList::Artists, rows_titled(&refs), ("artist", "artists"), 0, LIST_SHORT);
    let titles: Vec<&str> = index.iter().map(|r| r.title.as_str()).collect();
    assert_eq!(titles, ["A", "B", "C to Z and #"], "A keeps a row of its own");
}

#[test]
fn a_page_past_the_letters_goes_back_to_them() {
    // The library shrank, or the car gave more room, between two turns.
    let all = names("ABCDEFGHIJKLMN", 3);
    let refs: Vec<&str> = all.iter().map(String::as_str).collect();
    let lost = a_to_z(&CarList::Albums, rows_titled(&refs), ("album", "albums"), 99, LIST_SHORT);
    assert_eq!(lost, a_to_z(&CarList::Albums, rows_titled(&refs), ("album", "albums"), 0, LIST_SHORT));
}

#[tokio::test]
async fn now_playings_album_button_opens_the_playing_songs_album() {
    let (db, _dir) = synced(1, 2).await;
    let album = db.read(|c| queries::albums(c, AlbumSort::Name, 0, 1, None)).unwrap().items.remove(0);
    let now = NowKey { album_id: Some(album.id.clone()), ..Default::default() };
    let opened = db.read(|c| now_album(c, &now)).unwrap();
    assert_eq!(opened, Some(CarList::Songs { kind: ContextKind::Album, id: album.id.clone(), title: album.title.clone() }));
    let rows = db.read(|c| list(c, opened.as_ref().unwrap(), 10.0)).unwrap();
    assert_eq!(rows[0].title, "Play", "the album opens to Play, Shuffle and its songs");
    // Nothing playing, or a song whose album the library no longer has.
    assert_eq!(db.read(|c| now_album(c, &NowKey::default())).unwrap(), None);
    let gone = NowKey { album_id: Some("gone".into()), ..Default::default() };
    assert_eq!(db.read(|c| now_album(c, &gone)).unwrap(), None);
}

#[test]
fn page_turns_stay_when_offline() {
    let turn = CarItem {
        title: "Older releases".into(),
        subtitle: Some("3 more".into()),
        thumb: None,
        action: CarAction::Turn { list: CarList::Artist { id: "1".into(), name: "A".into() }, page: 1, room: LIST_SHORT },
    };
    let kept = Kept::default();
    assert_eq!(offline_rows(vec![turn.clone()], &kept, true), vec![turn.clone()], "turning a page needs no signal");
    assert_eq!(offline_rows(vec![turn.clone()], &kept, false), vec![turn]);
}

fn health(status: crate::plex::types::HealthStatus, cached_only: bool) -> crate::plex::types::Health {
    crate::plex::types::Health {
        status,
        server_name: None,
        connection: None,
        latency_ms: None,
        server_version: None,
        last_seen_at: None,
        scan: None,
        banner: None,
        files_available: true,
        cached_only,
    }
}

#[test]
fn reach_follows_sign_in_and_the_server() {
    use crate::plex::types::HealthStatus as H;
    use SavedSignIn as S;
    assert_eq!(reach(&health(H::NoAuth, false), S::None, false), Reach::SignedOut);
    assert_eq!(reach(&health(H::NoAuth, false), S::None, true), Reach::Online, "another server is set up");
    assert_eq!(reach(&health(H::NoAuth, true), S::None, false), Reach::Unreachable, "the server signed us out: downloads still play");
    assert_eq!(reach(&health(H::Offline, true), S::Saved, false), Reach::Unreachable);
    assert_eq!(reach(&health(H::Local, false), S::Saved, false), Reach::Online);
    assert_eq!(reach(&health(H::Starting, false), S::Saved, false), Reach::Online);
}

#[test]
fn a_sign_in_still_being_read_or_connected_is_never_signed_out() {
    // The car started the app with no signal: the saved sign-in is there,
    // but no server answered yet (plex.tv can take its full timeout).
    use crate::plex::types::HealthStatus as H;
    let starting = health(H::NoAuth, false);
    assert_eq!(reach(&starting, SavedSignIn::Saved, false), Reach::Unreachable);
    // The phone has been locked since it restarted, so the keychain can't
    // be read yet: downloads play, nothing says to sign in.
    assert_eq!(reach(&starting, SavedSignIn::Unknown, false), Reach::Unreachable);
    for tab in [Tab::Home, Tab::Library, Tab::Downloaded, Tab::Radio] {
        let rows = tab_rows(tab, reach(&starting, SavedSignIn::Saved, false), || library(false));
        assert!(rows.iter().all(|r| r.title != SIGN_IN), "{tab:?} says to sign in");
    }
    assert_eq!(tab_rows(Tab::Downloaded, reach(&starting, SavedSignIn::Unknown, false), || library(false)), library(false));
}

#[test]
fn signed_out_every_tab_says_to_sign_in() {
    for tab in [Tab::Home, Tab::Library, Tab::Downloaded, Tab::Radio] {
        let rows = tab_rows(tab, Reach::SignedOut, || panic!("nothing is read while signed out"));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "Open Platter on your phone to sign in");
        assert_eq!(rows[0].action, CarAction::Info);
    }
}

#[test]
fn out_of_reach_only_downloaded_lists_its_rows() {
    let kept = || library(false);
    for tab in [Tab::Home, Tab::Library, Tab::Radio] {
        let rows = tab_rows(tab, Reach::Unreachable, || panic!("{tab:?} is not read"));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, UNREACHABLE);
        assert_eq!(rows[0].action, CarAction::Info);
    }
    assert_eq!(tab_rows(Tab::Downloaded, Reach::Unreachable, kept), library(false));
    assert_eq!(tab_rows(Tab::Home, Reach::Online, kept), library(false));
}

fn queued(id: &str, title: &str) -> crate::audio::queue::QueueItem {
    let mut track = fake::generated(1, 1, 1).tracks.remove(0);
    track.title = title.into();
    track.track_artist = None;
    crate::audio::queue::QueueItem { item_id: id.into(), track, source: crate::audio::queue::ItemSource::Context }
}

#[test]
fn up_next_lists_the_hand_queued_songs_first_and_jumps() {
    let q = crate::audio::queue::QueueView {
        current: Some(queued("now", "Playing")),
        user_queue: vec![queued("u1", "Queued")],
        next_up: (0..150).map(|i| queued(&format!("n{i}"), &format!("Next {i}"))).collect(),
        history: vec![queued("h", "Earlier")],
        context: None,
    };
    let rows = up_next(&q);
    assert_eq!(rows.len(), LIST_MAX);
    assert_eq!(rows[0].title, "Queued");
    assert_eq!(rows[0].action, CarAction::Jump("u1".into()));
    assert_eq!(rows[1].action, CarAction::Jump("n0".into()));
    assert!(rows[0].subtitle.as_deref().is_some_and(|s| !s.is_empty()), "rows say who it's by");
    assert!(up_next(&crate::audio::queue::QueueView::default()).is_empty());
}

#[test]
fn repeat_button_cycles_off_all_one() {
    use crate::audio::queue::Repeat;
    assert_eq!(next_repeat(Repeat::Off), Repeat::All);
    assert_eq!(next_repeat(Repeat::All), Repeat::One);
    assert_eq!(next_repeat(Repeat::One), Repeat::Off);
}

#[test]
fn rows_playing_what_plays_now_are_marked() {
    let album = |id: &str| CarItem { title: "A".into(), subtitle: None, thumb: None, action: play(ContextKind::Album, id) };
    let playlist = CarItem { title: "P".into(), subtitle: None, thumb: None, action: play(ContextKind::Playlist, "p1") };
    let now = NowKey { context: Some((ContextKind::Playlist, "p1".into())), album_id: Some("al9".into()), track_id: None };
    assert!(is_playing(&playlist, &now), "the playing playlist");
    assert!(is_playing(&album("al9"), &now), "the album the playing song is on");
    assert!(!is_playing(&album("al1"), &now));
    // The same id under another kind isn't it.
    let mix = CarItem { title: "M".into(), subtitle: None, thumb: None, action: play(ContextKind::Mix, "p1") };
    assert!(!is_playing(&mix, &now));
    // Lists to open, and nothing playing, mark nothing.
    assert!(!is_playing(&open(CarList::Albums), &now));
    assert!(!is_playing(&playlist, &NowKey::default()));
}

#[tokio::test]
async fn home_lists_the_mixes_and_leaves_artists_out_of_the_covers() {
    let (db, _dir) = synced(4, 3).await;
    db.write(|c| {
        // An artist and an album played lately; only the album is a cover.
        c.execute_batch("UPDATE albums SET last_viewed_at = 1000 + rowid, view_count = 1")?;
        let ids: Vec<String> = c
            .prepare("SELECT id FROM tracks LIMIT 30")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let mix = crate::mixes::store::Stored {
            id: "daily-1".into(),
            kind: crate::mixes::MixKind::Daily,
            title: "Daily Mix 1".into(),
            description: "Some artists and more".into(),
            color: "#334455".into(),
            artist_ids: vec![],
            tag: None,
            tracks: ids.into_iter().map(|id| (id, false)).collect(),
        };
        crate::mixes::store::save_one(c, &mix, 0, "2026-10-20", 0)?;
        Ok(())
    })
    .unwrap();
    let sections = db.read(|c| home_sections(c, LIST_MAX)).unwrap();
    let made = sections.iter().find(|s| s.header.as_deref() == Some("Made for you")).expect("a mixes section");
    let CarRow::Item(m) = &made.rows[0] else { panic!("a mix row") };
    assert_eq!(m.title, "Daily Mix 1");
    assert!(opens(&m.action, ContextKind::Mix, "daily-1"));
    let CarRow::Covers { items, .. } = &sections[1].rows[0] else { panic!("covers") };
    assert!(items.iter().all(|i| !matches!(i.action, CarAction::Open(CarList::Artist { .. }))), "no artists among the covers");
}

#[test]
fn home_out_of_reach_or_signed_out_says_so() {
    let signed_out = tab_rows(Tab::Home, Reach::SignedOut, Vec::new);
    assert_eq!(signed_out[0].title, SIGN_IN);
    let away = tab_rows(Tab::Home, Reach::Unreachable, Vec::new);
    assert_eq!(away[0].title, UNREACHABLE);
}

#[test]
fn release_lines_say_year_and_kind() {
    assert_eq!(release_line(Some(2011), Some("album")).as_deref(), Some("2011"));
    assert_eq!(release_line(Some(2019), Some("ep")).as_deref(), Some("EP · 2019"));
    assert_eq!(release_line(None, Some("single")).as_deref(), Some("Single"));
    assert_eq!(release_line(None, None), None);
}

#[test]
fn covers_crop_to_a_centred_whole_pixel_square() {
    assert_eq!(square_crop(600, 600), None);
    assert_eq!(square_crop(0, 10), None);
    assert_eq!(square_crop(800, 600), Some((100, 0, 600)));
    assert_eq!(square_crop(600, 901), Some((0, 150, 600)), "odd sizes stay square");
}


fn connect(status: crate::audio::events::PlayerStatus) -> Connect {
    Connect {
        resume_on: true,
        reach: Reach::Online,
        status,
        track: Some(("t1".into(), false)),
        since_disconnect_s: None,
    }
}

#[test]
fn a_car_connecting_plays_on_where_you_left_off() {
    use crate::audio::events::PlayerStatus;
    assert_eq!(on_connect(&connect(PlayerStatus::Paused)), OnConnect::Resume);
    assert_eq!(on_connect(&connect(PlayerStatus::Idle)), OnConnect::Resume, "a fresh start with the saved queue");
    for busy in [PlayerStatus::Playing, PlayerStatus::Loading, PlayerStatus::Buffering, PlayerStatus::Error] {
        assert_eq!(on_connect(&connect(busy)), OnConnect::Nothing, "{busy:?}");
    }
    let off = Connect { resume_on: false, ..connect(PlayerStatus::Paused) };
    assert_eq!(on_connect(&off), OnConnect::Nothing, "the setting is off");
    let empty = Connect { track: None, ..connect(PlayerStatus::Paused) };
    assert_eq!(on_connect(&empty), OnConnect::Nothing, "nothing new is started");
    let out = Connect { reach: Reach::SignedOut, ..connect(PlayerStatus::Paused) };
    assert_eq!(on_connect(&out), OnConnect::Nothing);
}

#[test]
fn a_car_that_only_blinked_changes_nothing() {
    use crate::audio::events::PlayerStatus;
    let blink = Connect { since_disconnect_s: Some(RECONNECT_GRACE_S - 1), ..connect(PlayerStatus::Paused) };
    assert_eq!(on_connect(&blink), OnConnect::Nothing, "paused in the car, the cable wobbled");
    let later = Connect { since_disconnect_s: Some(RECONNECT_GRACE_S), ..connect(PlayerStatus::Paused) };
    assert_eq!(on_connect(&later), OnConnect::Resume, "a new drive");
}

#[test]
fn the_blink_line_is_thirty_seconds() {
    use crate::audio::events::PlayerStatus;
    assert_eq!(RECONNECT_GRACE_S, 30);
    let at = |s| on_connect(&Connect { since_disconnect_s: Some(s), ..connect(PlayerStatus::Paused) });
    assert_eq!(at(29), OnConnect::Nothing);
    assert_eq!(at(30), OnConnect::Resume);
    assert_eq!(at(0), OnConnect::Nothing);
}

#[test]
fn time_since_the_car_left_counts_the_phones_sleep() {
    assert_eq!(since_left(5, Some(5)), 5, "a blink on both clocks");
    assert_eq!(since_left(5, Some(8 * 3600)), 8 * 3600, "a short drive, then a night asleep");
    assert_eq!(since_left(40, Some(3)), 40, "the wall clock set back a little");
    assert_eq!(since_left(5, None), u64::MAX, "a wall clock that went backwards resumes");
    use crate::audio::events::PlayerStatus;
    let slept = Connect { since_disconnect_s: Some(since_left(5, Some(8 * 3600))), ..connect(PlayerStatus::Paused) };
    assert_eq!(on_connect(&slept), OnConnect::Resume);
}

#[test]
fn signed_out_never_resumes_even_a_kept_song() {
    use crate::audio::events::PlayerStatus;
    let c = Connect { reach: Reach::SignedOut, track: Some(("t1".into(), true)), ..connect(PlayerStatus::Paused) };
    assert_eq!(on_connect(&c), OnConnect::Nothing);
    let idle = Connect { status: PlayerStatus::Idle, ..c };
    assert_eq!(on_connect(&idle), OnConnect::Nothing);
}

#[test]
fn out_of_reach_only_a_kept_song_resumes() {
    use crate::audio::events::PlayerStatus;
    let streamed = Connect { reach: Reach::Unreachable, ..connect(PlayerStatus::Paused) };
    assert_eq!(on_connect(&streamed), OnConnect::Nothing, "it would only fail");
    let kept = Connect { track: Some(("t1".into(), true)), ..streamed };
    assert_eq!(on_connect(&kept), OnConnect::Resume);
}

fn row(title: &str, action: CarAction) -> CarItem {
    CarItem { title: title.into(), subtitle: None, thumb: None, action }
}

fn ctx(kind: ContextKind, id: &str) -> CarAction {
    CarAction::Play(PlayContext { kind, id: Some(id.into()), track_ids: None })
}

fn kept_album_a1() -> Kept {
    Kept {
        items: [(crate::downloads::store::ItemKind::Album, "a1".to_string())].into(),
        tracks: ["t1".to_string()].into(),
        ..Kept::default()
    }
}

#[test]
fn kept_knows_what_plays_with_no_signal() {
    let k = kept_album_a1();
    assert!(k.plays(&ctx(ContextKind::Album, "a1")));
    assert!(!k.plays(&ctx(ContextKind::Album, "a2")));
    assert!(!k.plays(&ctx(ContextKind::Playlist, "a1")), "kinds don't mix");
    assert!(!k.plays(&ctx(ContextKind::Liked, "liked")));
    assert!(!k.plays(&ctx(ContextKind::Artist, "x")), "Popular comes from the server");
    assert!(!k.plays(&ctx(ContextKind::Radio, "track:t1")));
    let some = CarAction::Play(PlayContext {
        kind: ContextKind::Tracks,
        id: None,
        track_ids: Some(vec!["t9".into(), "t1".into()]),
    });
    assert!(k.plays(&some), "a list with a kept song plays it");
    assert!(k.plays(&CarAction::ShuffleLibrary));
    assert!(!Kept::default().plays(&CarAction::ShuffleLibrary), "nothing kept, nothing to shuffle");
    for always in [CarAction::Open(CarList::Albums), CarAction::Jump("q".into()), CarAction::Info] {
        assert!(Kept::default().plays(&always), "{always:?}");
    }
    let liked = Kept { items: [(crate::downloads::store::ItemKind::Liked, String::new())].into(), ..Kept::default() };
    assert!(liked.plays(&ctx(ContextKind::Liked, "liked")), "Liked songs is kept under an empty id");
}

#[test]
fn offline_rows_hide_or_say_what_needs_a_connection() {
    let k = kept_album_a1();
    let rows = || {
        vec![
            row("Kept", ctx(ContextKind::Album, "a1")),
            row("Streamed", ctx(ContextKind::Album, "a2")),
            row("Albums", CarAction::Open(CarList::Albums)),
        ]
    };
    let only: Vec<_> = offline_rows(rows(), &k, true).into_iter().map(|r| r.title).collect();
    assert_eq!(only, ["Kept", "Albums"], "lists stay: they're filtered when opened");
    let all = offline_rows(rows(), &k, false);
    assert_eq!(all.len(), 3);
    assert_eq!(all[0], rows()[0], "a kept row is untouched");
    assert_eq!(all[1].subtitle.as_deref(), Some(NEEDS_CONNECTION));
    assert_eq!(all[1].action, CarAction::Info, "picking it does nothing");
}

#[test]
fn offline_home_keeps_covers_that_play_and_drops_empty_sections() {
    let k = kept_album_a1();
    let sections = vec![
        CarSection { header: None, rows: vec![CarRow::Item(row("Shuffle my library", CarAction::ShuffleLibrary))] },
        CarSection {
            header: None,
            rows: vec![CarRow::Covers {
                title: "Jump back in".into(),
                items: vec![row("a1", ctx(ContextKind::Album, "a1")), row("a2", ctx(ContextKind::Album, "a2"))],
            }],
        },
        CarSection { header: Some("Made for you".into()), rows: vec![CarRow::Item(row("Daily Mix 1", ctx(ContextKind::Mix, "m1")))] },
    ];
    let out = offline_sections(sections.clone(), &k, true);
    assert_eq!(out.len(), 2, "the mixes section had nothing kept");
    let CarRow::Covers { items, .. } = &out[1].rows[0] else { panic!("covers stay") };
    assert_eq!(items.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(), ["a1"]);
    // Without the setting the mix stays and says why it won't play; covers
    // still only show what plays.
    let out = offline_sections(sections, &k, false);
    assert_eq!(out.len(), 3);
    let CarRow::Item(mix) = &out[2].rows[0] else { panic!() };
    assert_eq!(mix.subtitle.as_deref(), Some(NEEDS_CONNECTION));
    let CarRow::Covers { items, .. } = &out[1].rows[0] else { panic!() };
    assert_eq!(items.len(), 1);
}

#[test]
fn offline_tab_with_nothing_playable_says_so() {
    let rows = vec![row("Streamed", ctx(ContextKind::Album, "a2"))];
    for only in [true, false] {
        let out = offline_tab(rows.clone(), &Kept::default(), only);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].title, UNREACHABLE);
    }
    let out = offline_tab(rows, &kept_album_a1(), true);
    assert_eq!(out[0].title, UNREACHABLE, "a2 isn't kept");
    let out = offline_tab(vec![row("Kept", ctx(ContextKind::Album, "a1"))], &kept_album_a1(), true);
    assert_eq!(out[0].title, "Kept");
}

#[tokio::test]
async fn kept_reads_finished_downloads_and_shuffle_draws_from_them() {
    use crate::downloads::store::{self, ItemKey, ItemKind};
    let (db, _dir) = synced(2, 2).await;
    let (album, tracks): (String, Vec<String>) = db
        .read(|c| {
            let album: String = c.query_row("SELECT id FROM albums ORDER BY id LIMIT 1", [], |r| r.get(0))?;
            let mut st = c.prepare("SELECT id FROM tracks WHERE album_id = ?1 ORDER BY id")?;
            let t = st.query_map([&album], |r| r.get(0))?.collect::<Result<Vec<String>, _>>()?;
            Ok((album, t))
        })
        .unwrap();
    db.write(|c| {
        let key = ItemKey::new(ItemKind::Album, &album);
        store::set_item(c, &key, "A", &tracks, 1)?;
        store::reconcile(c)?;
        Ok(())
    })
    .unwrap();
    let k = db.read(Kept::read).unwrap();
    assert!(k.items.is_empty() && k.tracks.is_empty(), "queued, not finished");
    assert!(db.read(shuffle_downloads_context).unwrap().track_ids.unwrap().is_empty());
    db.write(|c| {
        store::mark_done(c, &tracks[0], "/p", "original", "f0.flac", 10, 2)?;
        Ok(())
    })
    .unwrap();
    let k = db.read(Kept::read).unwrap();
    assert!(k.plays(&CarAction::Play(PlayContext { kind: ContextKind::Album, id: Some(album), track_ids: None })));
    assert_eq!(k.tracks, [tracks[0].clone()].into());
    assert_eq!(db.read(shuffle_downloads_context).unwrap().track_ids, Some(vec![tracks[0].clone()]));
    // Shuffle draws exactly the songs Kept counts: finished with a file.
    db.write(|c| {
        for t in &tracks[1..] {
            store::mark_done(c, t, "/p", "original", &format!("{t}.flac"), 10, 3)?;
        }
        Ok(())
    })
    .unwrap();
    let k = db.read(Kept::read).unwrap();
    let drawn: std::collections::HashSet<String> =
        db.read(shuffle_downloads_context).unwrap().track_ids.unwrap().into_iter().collect();
    assert_eq!(drawn, k.tracks);
}

#[tokio::test]
async fn downloaded_lists_what_is_kept_newest_first_and_plays_each() {
    use crate::downloads::store::{self, ItemKey, ItemKind};
    let (db, _dir) = synced(2, 2).await;
    let (album, tracks): (String, Vec<String>) = db
        .read(|c| {
            let album: String = c.query_row("SELECT id FROM albums ORDER BY id LIMIT 1", [], |r| r.get(0))?;
            let t = c.prepare("SELECT id FROM tracks ORDER BY id LIMIT 4")?.query_map([], |r| r.get(0))?.collect::<Result<Vec<String>, _>>()?;
            Ok((album, t))
        })
        .unwrap();
    db.write(|c| {
        store::set_item(c, &ItemKey::new(ItemKind::Album, &album), "Ignored for albums", &tracks[..1], 1)?;
        store::set_item(c, &ItemKey::new(ItemKind::Liked, "liked"), "Liked", &tracks[1..2], 2)?;
        store::set_item(c, &ItemKey::new(ItemKind::Playlist, "p1"), "Road trip", &tracks[2..3], 3)?;
        store::set_item(c, &ItemKey::new(ItemKind::Mix, "daily-1"), "Daily Mix 1", &tracks[2..4], 4)?;
        Ok(())
    })
    .unwrap();
    let rows = db.read(|c| downloaded(c, LIST_MAX)).unwrap();
    let titles: Vec<_> = rows.iter().map(|r| r.title.as_str()).collect();
    assert_eq!(&titles[..3], ["Daily Mix 1", "Road trip", "Liked songs"], "newest first");
    assert!(matches!(&rows[0].action, CarAction::Play(p) if p.kind == ContextKind::Tracks && p.track_ids.as_deref() == Some(&tracks[2..4])), "a mix plays the songs it was kept with");
    assert_eq!(rows[1].subtitle.as_deref(), Some("Playlist"));
    assert!(opens(&rows[1].action, ContextKind::Playlist, "p1"));
    assert!(opens(&rows[2].action, ContextKind::Liked, "liked"));
    // An album shows as the library has it, with who made it.
    assert_ne!(rows[3].title, "Ignored for albums");
    assert!(rows[3].subtitle.as_deref().is_some_and(|s| !s.is_empty()));
    assert!(opens(&rows[3].action, ContextKind::Album, &album));
}

#[tokio::test]
async fn downloaded_keeps_an_album_the_library_lost() {
    use crate::downloads::store::{self, ItemKey, ItemKind};
    let (db, _dir) = synced(1, 1).await;
    db.write(|c| store::set_item(c, &ItemKey::new(ItemKind::Album, "gone"), "Old album", &[], 1)).unwrap();
    let rows = db.read(|c| downloaded(c, LIST_MAX)).unwrap();
    assert_eq!(rows[0].title, "Old album", "its kept title, not a blank row");
    assert!(opens(&rows[0].action, ContextKind::Album, "gone"));
}

#[tokio::test]
async fn jump_back_in_holds_one_row_of_covers() {
    let (db, _dir) = synced(10, 3).await;
    db.write(|c| Ok(c.execute_batch("UPDATE albums SET last_viewed_at = 1000 + rowid, view_count = 1")?)).unwrap();
    let sections = db.read(|c| home_sections(c, LIST_MAX)).unwrap();
    let CarRow::Covers { items, .. } = &sections[1].rows[0] else { panic!("covers") };
    assert_eq!(items.len(), COVERS_MAX, "30 played albums, one row");
}

#[tokio::test]
async fn made_for_you_shows_at_most_the_cap_in_shelf_order() {
    let (db, _dir) = synced(6, 3).await;
    db.write(|c| {
        let ids: Vec<String> = c.prepare("SELECT id FROM tracks")?.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        for i in 0..MIXES_MAX + 3 {
            let mix = crate::mixes::store::Stored {
                id: format!("daily-{i}"),
                kind: crate::mixes::MixKind::Daily,
                title: format!("Daily Mix {i}"),
                description: String::new(),
                color: "#334455".into(),
                artist_ids: vec![],
                tag: None,
                tracks: ids.iter().map(|id| (id.clone(), false)).collect(),
            };
            crate::mixes::store::save_one(c, &mix, i, "2026-10-20", 0)?;
        }
        Ok(())
    })
    .unwrap();
    let sections = db.read(|c| home_sections(c, LIST_MAX)).unwrap();
    let made = sections.iter().find(|s| s.header.as_deref() == Some("Made for you")).expect("mixes");
    assert_eq!(made.rows.len(), MIXES_MAX);
    let CarRow::Item(first) = &made.rows[0] else { panic!() };
    assert_eq!(first.title, "Daily Mix 0");
    assert_eq!(first.subtitle, None, "no empty line under a mix without a description");
}

#[tokio::test]
async fn radio_offers_an_album_not_played_in_a_while() {
    let (db, _dir) = synced(3, 2).await;
    db.write(|c| Ok(c.execute_batch("UPDATE albums SET view_count = 1, last_viewed_at = 1000 WHERE rowid = 1")?)).unwrap();
    let rows = db.read(|c| radio(c, None, &RadioPicks::draw(c, None)?)).unwrap();
    let old = rows.iter().find(|r| r.title == "One you haven't played in a while").expect("the forgotten album");
    assert!(old.subtitle.as_deref().is_some_and(|s| s.contains(" by ")));
    assert!(matches!(&old.action, CarAction::Play(p) if p.kind == ContextKind::Album));
}

fn opens(a: &CarAction, kind: ContextKind, id: &str) -> bool {
    matches!(a, CarAction::Open(CarList::Songs { kind: k, id: i, .. }) if *k == kind && i == id)
}

#[tokio::test]
async fn an_album_opens_to_play_shuffle_then_its_songs() {
    let (db, _dir) = synced(1, 1).await;
    let albums = db.read(|c| list(c, &CarList::Albums, 10.0)).unwrap();
    let CarAction::Open(which) = &albums[0].action else { panic!("opens") };
    assert_eq!(which.title(), albums[0].title, "titled with the album");
    let rows = db.read(|c| list(c, which, 10.0)).unwrap();
    assert_eq!(rows[0].title, "Play");
    assert_eq!(rows[0].subtitle.as_deref(), Some("3 songs"));
    assert!(matches!(&rows[0].action, CarAction::Start { context, shuffle: false } if context.kind == ContextKind::Album));
    assert_eq!(rows[1].title, "Shuffle");
    assert!(matches!(&rows[1].action, CarAction::Start { context, shuffle: true } if context.kind == ContextKind::Album));
    assert_eq!(rows.len(), 2 + 3 + 1, "then its three songs, and more by the artist");
    for (n, r) in rows[2..5].iter().enumerate() {
        assert!(
            matches!(&r.action, CarAction::PlayFrom { context, track_id, index } if context.kind == ContextKind::Album && !track_id.is_empty() && *index == n),
            "a song plays the album from its own place"
        );
        assert!(r.thumb.is_none(), "an album's songs share its cover");
    }
}

#[test]
fn an_opened_album_is_marked_while_it_plays() {
    let row = CarItem { title: "A".into(), subtitle: None, thumb: None, action: songs(ContextKind::Album, "al1", "A") };
    let now = NowKey { context: Some((ContextKind::Album, "al1".into())), album_id: None, track_id: Some("t2".into()) };
    assert!(is_playing(&row, &now));
    assert!(is_playing(&row, &NowKey { album_id: Some("al1".into()), ..Default::default() }));
    assert!(!is_playing(&row, &NowKey::default()));
    // Inside the opened album: the playing song is marked, Play and Shuffle aren't.
    let ctx = PlayContext { kind: ContextKind::Album, id: Some("al1".into()), track_ids: None };
    let song = |t: &str| CarItem { title: t.into(), subtitle: None, thumb: None, action: CarAction::PlayFrom { context: ctx.clone(), track_id: t.into(), index: 0 } };
    assert!(is_playing(&song("t2"), &now));
    assert!(!is_playing(&song("t1"), &now));
    let start = CarItem { title: "Play".into(), subtitle: None, thumb: None, action: CarAction::Start { context: ctx.clone(), shuffle: false } };
    assert!(!is_playing(&start, &now));
    // The same song playing from another list isn't this row.
    let elsewhere = NowKey { context: Some((ContextKind::Playlist, "p1".into())), track_id: Some("t2".into()), ..Default::default() };
    assert!(!is_playing(&song("t2"), &elsewhere));
}

#[test]
fn offline_a_kept_album_opens_and_its_kept_songs_play() {
    let mut kept = Kept::default();
    kept.items.insert((crate::downloads::store::ItemKind::Album, "al1".into()));
    kept.tracks.insert("t1".into());
    assert!(kept.plays(&songs(ContextKind::Album, "al1", "A")));
    assert!(!kept.plays(&songs(ContextKind::Album, "al2", "B")));
    let ctx = PlayContext { kind: ContextKind::Album, id: Some("al1".into()), track_ids: None };
    assert!(kept.plays(&CarAction::PlayFrom { context: ctx.clone(), track_id: "t1".into(), index: 0 }));
    assert!(!kept.plays(&CarAction::PlayFrom { context: ctx, track_id: "t2".into(), index: 1 }));
    // Kept playlists, Liked songs and mixes open with no signal too.
    use crate::downloads::store::ItemKind;
    kept.items.insert((ItemKind::Playlist, "p1".into()));
    kept.items.insert((ItemKind::Liked, String::new()));
    kept.items.insert((ItemKind::Mix, "m1".into()));
    assert!(kept.plays(&songs(ContextKind::Playlist, "p1", "P")));
    assert!(kept.plays(&songs(ContextKind::Liked, "liked", "Liked songs")));
    assert!(kept.plays(&songs(ContextKind::Mix, "m1", "M")));
    assert!(!kept.plays(&songs(ContextKind::Playlist, "p2", "Q")));
}

/// A mix called "Big" of `n` songs.
fn big_mix(db: &DbHandle, n: usize) -> CarList {
    let ids: Vec<String> = db.read(|c| Ok(c.prepare("SELECT id FROM tracks")?.query_map([], |r| r.get(0))?.collect::<Result<Vec<String>, _>>()?)).unwrap();
    db.write(|c| crate::mixes::store::save_one(c, &mix("big", "Big", ids.iter().cycle().take(n).cloned().collect()), 0, "2026-10-20", 0)).unwrap();
    CarList::Songs { kind: ContextKind::Mix, id: "big".into(), title: "Big".into() }
}

fn mix(id: &str, title: &str, tracks: Vec<String>) -> crate::mixes::store::Stored {
    crate::mixes::store::Stored {
        id: id.into(),
        kind: crate::mixes::MixKind::Daily,
        title: title.into(),
        description: String::new(),
        color: "#000000".into(),
        artist_ids: vec![],
        tag: None,
        tracks: tracks.into_iter().map(|id| (id, false)).collect(),
    }
}

/// Every page of a list, turned from the first to the last.
fn turned(db: &DbHandle, which: &CarList, view: &View) -> Vec<Vec<CarItem>> {
    let mut pages = vec![db.read(|c| super::page(c, which, view, 0)).unwrap()];
    while let Some(CarAction::Turn { page, .. }) = pages.last().unwrap().last().map(|r| r.action.clone()).filter(|a| matches!(a, CarAction::Turn { page, .. } if *page == pages.len())) {
        pages.push(db.read(|c| super::page(c, which, view, page)).unwrap());
    }
    pages
}

#[tokio::test]
async fn every_song_of_a_long_list_is_reached_once_in_every_car() {
    let (db, _dir) = synced(1, 1).await;
    let which = big_mix(&db, 150);
    for room in [LIST_SHORT, 40, 500] {
        let pages = turned(&db, &which, &View { liked_min: 10.0, room, offline: None });
        assert!(pages.iter().all(|p| p.len() <= room.min(LIST_MAX)), "no page is longer than the car shows");
        assert_eq!(titles(&pages[0])[..2], ["Play", "Shuffle"]);
        assert_eq!(pages[0].last().unwrap().title, "More songs");
        assert!(pages[1..].iter().all(|p| p[0].title == "Earlier songs"));
        let places: Vec<usize> = pages
            .iter()
            .flatten()
            .filter_map(|r| match &r.action {
                CarAction::PlayFrom { index, .. } => Some(*index),
                _ => None,
            })
            .collect();
        assert_eq!(places, (0..150).collect::<Vec<_>>(), "room {room}: each plays from its own place");
    }
}

#[tokio::test]
async fn with_no_signal_pages_are_cut_from_whats_kept() {
    let (db, _dir) = synced(1, 4).await;
    let which = big_mix(&db, 120);
    let one: String = db.read(|c| Ok(c.query_row("SELECT id FROM tracks ORDER BY id LIMIT 1", [], |r| r.get(0))?)).unwrap();
    // One song in twelve is kept: ten rows, all on one page.
    let kept = Kept { tracks: [one].into(), items: [(ItemKind::Mix, "big".to_string())].into(), ..Kept::default() };
    let view = |only| View { liked_min: 10.0, room: LIST_SHORT, offline: Some(Offline { kept: kept.clone(), only }) };
    let pages = turned(&db, &which, &view(true));
    assert_eq!(pages.len(), 1);
    assert_eq!(pages[0].len(), 2 + 10);
    // Shown with the rest, they still say what needs a connection.
    let all = turned(&db, &which, &view(false));
    assert!(all.len() > 5);
    assert!(all.iter().flatten().any(|r| r.subtitle.as_deref() == Some(NEEDS_CONNECTION)));
}

#[tokio::test]
async fn long_shelves_turn_their_pages() {
    let (db, _dir) = synced(8, 5).await;
    let view = View { liked_min: 10.0, room: LIST_SHORT, offline: None };
    let pages = turned(&db, &CarList::RecentlyAdded, &view);
    let albums: Vec<_> = pages.iter().flatten().filter(|r| !matches!(r.action, CarAction::Turn { .. })).collect();
    assert_eq!(albums.len(), 40);
    assert_eq!(pages[0].last().unwrap().title, "Older");
    assert_eq!(pages[0].last().unwrap().subtitle.as_deref(), Some("29 more"));
    assert_eq!(pages[1][0].title, "Newer");
}

#[tokio::test]
async fn home_fits_a_car_that_shows_twelve_rows() {
    let (db, _dir) = synced(2, 2).await;
    let songs: Vec<String> = db.read(|c| Ok(c.prepare("SELECT id FROM tracks")?.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)).unwrap();
    // A mix shows once it has enough songs.
    let songs: Vec<String> = songs.iter().cycle().take(60).cloned().collect();
    db.write(|c| {
        c.execute_batch("UPDATE albums SET last_viewed_at = 1000 + rowid, view_count = 1")?;
        for i in 0..15 {
            crate::mixes::store::save_one(c, &mix(&format!("m{i}"), &format!("Mix {i}"), songs.clone()), i, "2026-10-20", 0)?;
        }
        Ok(())
    })
    .unwrap();
    for (room, mixes) in [(LIST_SHORT, 6), (LIST_MAX, MIXES_MAX - 1)] {
        let home = db.read(|c| home_sections(c, room)).unwrap();
        assert!(home.iter().map(|s| s.rows.len()).sum::<usize>() <= room.min(17), "room {room}");
        let made = home.iter().find(|s| s.header.as_deref() == Some("Made for you")).unwrap();
        assert_eq!(made.rows.len(), mixes + 1);
        let CarRow::Item(all) = made.rows.last().unwrap() else { panic!("a row") };
        assert_eq!((all.title.as_str(), all.subtitle.as_deref()), ("All mixes", Some("15 in all")));
        assert_eq!(all.action, CarAction::Open(CarList::Mixes));
        assert_eq!(home.last().unwrap().rows.len(), 2, "the longer lists are never cut off");
    }
    assert_eq!(db.read(|c| list(c, &CarList::Mixes, 10.0)).unwrap().len(), 15);
}

#[tokio::test]
async fn a_long_downloaded_tab_opens_the_rest() {
    use crate::downloads::store::{self, ItemKey};
    let (db, _dir) = synced(4, 5).await;
    db.write(|c| {
        let ids: Vec<String> = c.prepare("SELECT id FROM albums")?.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        for id in ids {
            store::set_item(c, &ItemKey::new(ItemKind::Album, &id), "A", &["t".to_string()], 1)?;
        }
        Ok(())
    })
    .unwrap();
    let tab = db.read(|c| downloaded(c, LIST_SHORT)).unwrap();
    assert_eq!(tab.len(), LIST_SHORT);
    let last = tab.last().unwrap();
    assert_eq!((last.title.as_str(), last.subtitle.as_deref()), ("All downloads", Some("20 in all")));
    assert_eq!(last.action, CarAction::Open(CarList::Downloaded));
    assert_eq!(db.read(|c| list(c, &CarList::Downloaded, 10.0)).unwrap().len(), 20);
    assert_eq!(db.read(|c| downloaded(c, 20)).unwrap().len(), 20, "it all fits: no extra row");
}

#[tokio::test]
async fn an_album_ends_with_more_by_its_artist() {
    let (db, _dir) = synced(2, 3).await;
    let (id, artist_id, artist): (String, String, String) =
        db.read(|c| Ok(c.query_row("SELECT id, artist_id, artist_title FROM albums LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?)).unwrap();
    let which = CarList::Songs { kind: ContextKind::Album, id: id.clone(), title: "A".into() };
    let rows = db.read(|c| list(c, &which, 10.0)).unwrap();
    let last = rows.last().unwrap();
    assert_eq!(last.title, format!("More by {artist}"));
    assert_eq!(last.action, CarAction::Open(CarList::Artist { id: artist_id, name: artist }));
    db.write(|c| Ok(c.execute("UPDATE albums SET artist_title = 'Various Artists' WHERE id = ?1", [&id])?)).unwrap();
    let rows = db.read(|c| list(c, &which, 10.0)).unwrap();
    assert!(matches!(rows.last().unwrap().action, CarAction::PlayFrom { .. }), "nobody to open for a compilation");
}

#[tokio::test]
async fn with_no_signal_artists_are_the_ones_with_songs_on_the_phone() {
    use crate::downloads::store::{self, ItemKey};
    let (db, _dir) = synced(5, 2).await;
    let (song, artist_id): (String, String) = db.read(|c| Ok(c.query_row("SELECT id, artist_id FROM tracks ORDER BY id LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?)))?)).unwrap();
    db.write(|c| {
        // Kept through a playlist, so no album of theirs is.
        store::set_item(c, &ItemKey::new(ItemKind::Playlist, "p"), "P", std::slice::from_ref(&song), 1)?;
        store::reconcile(c)?;
        store::mark_done(c, &song, "/p", "original", "f0.flac", 10, 2)?;
        Ok(())
    })
    .unwrap();
    let view = View { liked_min: 10.0, room: LIST_SHORT, offline: Some(Offline { kept: db.read(Kept::read).unwrap(), only: true }) };
    let artists = db.read(|c| super::page(c, &CarList::Artists, &view, 0)).unwrap();
    assert_eq!(artists.len(), 1);
    let CarAction::Open(which @ CarList::Artist { id, .. }) = &artists[0].action else { panic!("opens the artist") };
    assert_eq!(*id, artist_id);
    let rows = db.read(|c| super::page(c, which, &view, 0)).unwrap();
    assert_eq!(titles(&rows), ["Downloaded songs"]);
    let CarAction::Play(ctx) = &rows[0].action else { panic!("plays") };
    assert_eq!(ctx.track_ids, Some(vec![song]));
}

#[tokio::test]
async fn searching_in_the_car_finds_each_kind_and_says_what_it_is() {
    let (db, _dir) = synced(3, 2).await;
    let (song, song_id, album_id, album, artist): (String, String, String, String, String) = db
        .read(|c| {
            let sql = "SELECT title, id, album_id, album_title, artist_title FROM tracks ORDER BY id LIMIT 1";
            Ok(c.query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?)
        })
        .unwrap();
    let rows = search_rows(&db, &song, None).unwrap();
    let hit = rows.iter().find(|r| r.action == CarAction::PlaySong { album_id: album_id.clone(), track_id: song_id.clone() }).expect("the song");
    assert_eq!(hit.subtitle.as_deref(), Some(format!("Song by {artist}").as_str()));
    let rows = search_rows(&db, &artist, None).unwrap();
    assert_eq!((rows[0].title.as_str(), rows[0].subtitle.as_deref()), (artist.as_str(), Some("Artist")));
    let rows = search_rows(&db, &album, None).unwrap();
    assert!(rows.iter().any(|r| opens(&r.action, ContextKind::Album, &album_id) && r.subtitle.as_deref() == Some(format!("Album by {artist}").as_str())));
    for rows in [&rows, &search_rows(&db, "a", None).unwrap()] {
        assert!(rows.len() <= FOUND_MAX);
        assert!(rows.iter().enumerate().all(|(i, r)| !rows[..i].contains(r)), "nothing is listed twice");
    }
    assert!(search_rows(&db, "  ", None).unwrap().is_empty(), "nothing typed yet");
}

#[tokio::test]
async fn a_search_that_finds_nothing_says_what_to_do() {
    let (db, _dir) = synced(2, 2).await;
    let rows = search_rows(&db, "zzqxv", None).unwrap();
    assert_eq!((rows.len(), &rows[0].action), (1, &CarAction::Info));
    assert_eq!(rows[0].subtitle.as_deref(), Some(ASK_SIRI));
    // With no signal, music that isn't on the phone isn't offered.
    let song: String = db.read(|c| Ok(c.query_row("SELECT title FROM tracks LIMIT 1", [], |r| r.get(0))?)).unwrap();
    let rows = search_rows(&db, &song, Some(&Offline { kept: Kept::default(), only: true })).unwrap();
    assert_eq!((rows.len(), rows[0].title.as_str()), (1, "Nothing on your phone by that name"));
}

#[test]
fn a_page_turned_while_driving_off_fits_the_car() {
    assert_eq!(turned_to(3, LIST_SHORT, LIST_SHORT), (3, LIST_SHORT));
    assert_eq!(turned_to(1, LIST_MAX, 500), (1, LIST_MAX));
    assert_eq!(turned_to(1, LIST_SHORT, 500), (1, LIST_SHORT), "parked: the pages stay as they are");
    assert_eq!(turned_to(1, LIST_MAX, 12), (0, LIST_SHORT));
    assert_eq!(turned_to(1, LIST_MAX, 0), (0, LIST_SHORT));
}

#[test]
fn the_car_says_why_a_row_wont_play() {
    assert!(wont_play(true)[0].contains("connection"));
    assert_ne!(wont_play(true), wont_play(false));
    for said in [wont_play(true), wont_play(false), NO_KEYBOARD] {
        assert!(said[0].len() > said[1].len(), "the longest first");
    }
}

#[tokio::test]
async fn a_playlist_made_here_opens_by_its_old_id_and_rows_match_what_plays() {
    let (db, _dir) = synced(2, 2).await;
    let ids: Vec<String> = db
        .read(|c| {
            let album: String = c.query_row("SELECT id FROM albums ORDER BY id LIMIT 1", [], |r| r.get(0))?;
            Ok(queries::album_tracks(c, &album)?.into_iter().map(|t| t.id).collect())
        })
        .unwrap();
    // Made here, then created in Plex under a new id; a song in it twice,
    // and one the library no longer has between them.
    let local = db
        .write(|c| {
            let p = crate::db::playlists::create_local(c, "Drive")?;
            let rows = vec![ids[0].clone(), "gone".to_string(), ids[1].clone(), ids[0].clone()];
            crate::db::playlists::add(c, &p.id, &rows, &crate::db::playlists::Place::End)?;
            crate::db::playlists::adopt(c, &p.id, "9001")?;
            Ok(p.id)
        })
        .unwrap();
    let rows = db.read(|c| list(c, &CarList::Songs { kind: ContextKind::Playlist, id: local.clone(), title: "Drive".into() }, 10.0)).unwrap();
    let played = db.read(|c| Ok(queries::playlist_page(c, &local)?.tracks)).unwrap();
    let songs: Vec<(&str, usize)> = rows
        .iter()
        .filter_map(|r| match &r.action {
            CarAction::PlayFrom { track_id, index, .. } => Some((track_id.as_str(), *index)),
            _ => None,
        })
        .collect();
    assert_eq!(songs.len(), played.len(), "every song shows");
    for (track, index) in songs {
        assert_eq!(played[index].id, track, "row {index} is that song in what plays");
    }
}

#[test]
fn a_like_that_fails_puts_the_heart_back_unless_the_car_moved_on() {
    // Tapped to like, the like failed, still on that song: back to not liked.
    assert!(like_goes_back(Some("t1"), true, "t1", true));
    // Another song showing now.
    assert!(!like_goes_back(Some("t2"), true, "t1", true));
    assert!(!like_goes_back(None, true, "t1", true));
    // Tapped again since: that tap's state stands.
    assert!(!like_goes_back(Some("t1"), false, "t1", true));
}

#[tokio::test]
async fn playlists_show_in_the_phone_librarys_order() {
    let dir = tempfile::tempdir().unwrap();
    let db = DbHandle::open(dir.path().join("library.db")).unwrap();
    db.write(|c| {
        for (id, title) in [("p1", "Alpha"), ("p2", "Bravo"), ("p3", "Charlie"), ("p4", "Delta")] {
            c.execute("INSERT INTO playlists (id, title) VALUES (?1, ?2)", [id, title])?;
        }
        Ok(())
    })
    .unwrap();
    let titles = |db: &DbHandle| -> Vec<String> {
        db.read(|c| list(c, &CarList::Playlists, 10.0)).unwrap().into_iter().map(|i| i.title).collect()
    };
    // Before the phone says, A to Z (nothing played yet).
    assert_eq!(titles(&db), ["Alpha", "Bravo", "Charlie", "Delta"]);
    // The phone's order; one it hasn't placed yet (a new playlist) follows.
    let ids = serde_json::json!(["p3", "p1", "p4"]).to_string();
    db.write(move |c| crate::db::store::kv_set(c, crate::db::queries::PLAYLIST_ORDER_KEY, &ids)).unwrap();
    assert_eq!(titles(&db), ["Charlie", "Alpha", "Delta", "Bravo"]);
    // A saved order that can't be read is ignored, not an error.
    db.write(|c| crate::db::store::kv_set(c, crate::db::queries::PLAYLIST_ORDER_KEY, "not json")).unwrap();
    assert_eq!(titles(&db), ["Alpha", "Bravo", "Charlie", "Delta"]);
}
