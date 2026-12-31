//! One artist under several names, editions of one album, and leaks kept
//! next to the released song.

use std::collections::HashMap;

use rusqlite::{Connection, params};

use super::fold::{filed_under, fold_artist, fold_artist_as_written};
use super::index::{self, holds_official, says_leak};
use crate::db::schema;
use crate::import::SongIn;
use crate::import::matching::{Matcher, Outcome, Status, album_found};

const A: &str = "aaaaaaaa";

fn db() -> (tempfile::TempDir, Connection) {
    let dir = tempfile::tempdir().unwrap();
    let mut c = schema::open_writer(&dir.path().join("t.db")).unwrap();
    schema::migrate(&mut c).unwrap();
    (dir, c)
}

fn album(c: &Connection, id: &str, title: &str) {
    c.execute(
        "INSERT INTO albums (id, title, sort_title, artist_id, artist_title, track_count, src, matched, subformats)
         VALUES (?1, ?2, ?2, 'aaaaaaaa:ar', 'Kanye West', 1, ?3, 1, '[]')",
        params![format!("{A}:{id}"), title, A],
    )
    .unwrap();
}

/// A 200 second song on an album filed under Kanye West, crediting `line`.
fn song(c: &Connection, id: &str, al: &str, line: Option<&str>, title: &str, bits: u32) {
    let album: String = c.query_row("SELECT title FROM albums WHERE id = ?1", [format!("{A}:{al}")], |r| r.get(0)).unwrap();
    c.execute(
        "INSERT INTO tracks (id, title, album_id, album_title, artist_id, artist_title, track_artist, duration_ms, part_key, src, codec, bit_depth, sample_rate)
         VALUES (?1, ?2, ?3, ?4, 'aaaaaaaa:ar', 'Kanye West', ?5, 200000, ?6, ?7, 'flac', ?8, 44100)",
        params![format!("{A}:{id}"), title, format!("{A}:{al}"), album, line, format!("/p/{id}"), A, bits],
    )
    .unwrap();
}

fn tagged(c: &Connection, id: &str, status: &str, note: &str) {
    c.execute(
        "INSERT OR REPLACE INTO file_tags (part_key, status, tag_status, version_note, release, scanned_at) VALUES (?1, 'ok', ?2, ?3, lower(?2), 1)",
        params![format!("/p/{id}"), status, note],
    )
    .unwrap();
}

fn from(artist: &str, title: &str, album: &str, ms: u64) -> SongIn {
    SongIn {
        artist: artist.into(),
        title: title.into(),
        album: Some(album.to_string()).filter(|a| !a.is_empty()),
        duration_ms: Some(ms).filter(|m| *m > 0),
        ..Default::default()
    }
}

fn wanted(c: &Connection, s: &SongIn) -> Outcome {
    Matcher::new(c, HashMap::new()).find_released(s).unwrap()
}

fn id(o: &Outcome) -> Option<&str> {
    assert_eq!(o.status == Status::Matched, o.track_id.is_some());
    o.track_id.as_deref().and_then(|t| t.strip_prefix("aaaaaaaa:"))
}

#[test]
fn a_changed_name_is_one_name_and_stored_keys_keep_theirs() {
    assert_eq!(fold_artist("Ye"), "kanye west");
    assert_eq!(fold_artist("YE"), fold_artist("Kanye West"));
    assert_eq!(fold_artist_as_written("Ye"), "ye");
    assert_eq!(fold_artist("Yes"), "yes");
    assert_eq!(fold_artist("Ye Olde Band"), "ye olde band");
    for group in ["¥$", "KIDS SEE GHOSTS", "Kids See Ghosts"] {
        assert_eq!(filed_under(&fold_artist(group)), Some("kanye west"), "{group}");
    }
    assert_eq!(filed_under("kanye west"), None);
}

#[test]
fn songs_come_out_under_every_name_the_artist_goes_by() {
    let (_d, c) = db();
    album(&c, "al", "Tall Year");
    song(&c, "1", "al", None, "Night Engine", 16);
    song(&c, "2", "al", Some("JAY-Z & Kanye West"), "Two Crowns", 16);
    song(&c, "3", "al", None, "Paper Throne", 16);
    index::rebuild(&c).unwrap();
    for name in ["Ye", "Kanye West", "¥$", "KIDS SEE GHOSTS"] {
        assert_eq!(id(&wanted(&c, &from(name, "Night Engine", "Tall Year", 200_000))), Some("1"), "{name}");
        assert!(album_found(&c, name, &[], "Tall Year").unwrap(), "{name}");
    }
    // Either artist of a joint line.
    assert_eq!(id(&wanted(&c, &from("JAY-Z", "Two Crowns", "Tall Year", 200_000))), Some("2"));
    // A song whose file names only the other artist.
    let mut s = from("JAY-Z", "Paper Throne", "Tall Year", 200_000);
    assert_eq!(wanted(&c, &s).status, Status::Missing);
    s.also = vec!["Kanye West".into()];
    assert_eq!(id(&wanted(&c, &s)), Some("3"));
    // By another credited artist the title alone doesn't do.
    s = SongIn { album: Some("Elsewhere".into()), duration_ms: Some(260_000), ..s };
    assert_eq!(wanted(&c, &s).status, Status::Missing);
    assert!(album_found(&c, "Somebody Else", &["Ye".into()], "Tall Year").unwrap());
    assert!(!album_found(&c, "Somebody Else", &[], "Tall Year").unwrap());
}

#[test]
fn the_edition_a_song_came_from_goes_first_then_the_better_files_then_the_plainer_title() {
    let (_d, c) = db();
    album(&c, "plain", "Tall Year");
    album(&c, "deluxe", "Tall Year (Deluxe)");
    album(&c, "disc", "Tall Year (Physical Release)");
    song(&c, "1", "plain", None, "Night Engine", 16);
    song(&c, "2", "deluxe", None, "Night Engine", 24);
    song(&c, "3", "disc", None, "Night Engine", 16);
    song(&c, "4", "plain", None, "Slow Bloom", 24);
    song(&c, "5", "deluxe", None, "Slow Bloom", 24);
    song(&c, "6", "disc", None, "Slow Bloom", 24);
    index::rebuild(&c).unwrap();
    let find = |title: &str, album: &str| wanted(&c, &from("Ye", title, album, 200_000)).track_id.unwrap().replace("aaaaaaaa:", "");
    assert_eq!(find("Night Engine", "Tall Year"), "1");
    assert_eq!(find("Night Engine", "TALL YEAR (deluxe)"), "2");
    assert_eq!(find("Night Engine", "Tall Year (Physical Release)"), "3");
    assert_eq!(find("Night Engine", "Night Engine"), "2", "from its single, the better file");
    assert_eq!(find("Slow Bloom", "Slow Bloom"), "4", "files as good, the plainer title");
}

#[test]
fn another_length_on_the_same_album_is_still_the_song() {
    let (_d, c) = db();
    album(&c, "al", "Tall Year");
    song(&c, "1", "al", None, "Night Engine", 16);
    index::rebuild(&c).unwrap();
    let o = wanted(&c, &from("Ye", "Night Engine", "Tall Year", 231_000));
    assert_eq!((o.status, o.confidence), (Status::Matched, 50));
    // On another album it may be another cut, so it's asked about.
    assert_eq!(wanted(&c, &from("Ye", "Night Engine", "Live Year", 231_000)).status, Status::Unsure);
    // And a remix of that album's song is another version.
    assert_eq!(wanted(&c, &from("Ye", "Night Engine (Remix)", "Tall Year", 200_000)).status, Status::Unsure);
}

#[test]
fn a_leak_marked_released_isnt_the_released_song() {
    let (_d, c) = db();
    album(&c, "al", "Lost Year");
    for (n, title, note) in [
        ("1", "Night Engine", "V19 OG mix file"),
        ("2", "Slow Bloom", "Single"),
        ("3", "Paper Throne", "Official release (Digital)"),
        ("4", "Two Crowns", "Official release, V2 on streaming"),
    ] {
        song(&c, n, "al", None, title, 24);
        tagged(&c, n, "Released", note);
    }
    index::rebuild(&c).unwrap();
    let held = |t: &str| holds_official(&c, "Ye", t, t).unwrap().map(|x| x.replace("aaaaaaaa:", ""));
    assert_eq!(held("Night Engine"), None);
    assert_eq!(held("Slow Bloom").as_deref(), Some("2"));
    assert_eq!(held("Paper Throne").as_deref(), Some("3"));
    assert_eq!(held("Two Crowns").as_deref(), Some("4"));
    assert_eq!(held("Never Made"), None);
    // Plays still count for the copy that was heard.
    let play = Matcher::new(&c, HashMap::new()).find(&from("Ye", "Night Engine", "", 0)).unwrap();
    assert_eq!(id(&play), Some("1"));
}

#[test]
fn an_unreleased_build_never_stands_in_for_the_album() {
    let (_d, c) = db();
    album(&c, "build", "Lost Year");
    album(&c, "al", "Tall Year");
    song(&c, "1", "build", None, "Night Engine", 24);
    song(&c, "2", "al", None, "Night Engine", 16);
    song(&c, "3", "build", None, "Slow Bloom", 24);
    tagged(&c, "1", "Released", "Single");
    tagged(&c, "2", "Released", "Official release");
    tagged(&c, "3", "Leaked", "V3");
    index::rebuild(&c).unwrap();
    assert_eq!(id(&wanted(&c, &from("Ye", "Night Engine", "Night Engine", 200_000))), Some("2"), "the official copy, though the other file is better");
    assert_eq!(wanted(&c, &from("Ye", "Slow Bloom", "Slow Bloom", 200_000)).status, Status::Missing);
}

#[test]
fn notes_that_say_a_file_leaked() {
    for n in ["V61 OG master", "V67\u{2013}V68 leaked Logic export", "Twitter post", "tracker copy", "OG file", "Snippet"] {
        assert!(says_leak(n), "{n}");
    }
    for n in ["", "Single", "2019 TV release", "Official release", "Official release (leaked early)", "Remastered 2011", "Album Version", "Live", "Vinyl", "Demo", "Reference mix", "V2", "Post Malone remix"] {
        assert!(!says_leak(n), "{n}");
    }
}
