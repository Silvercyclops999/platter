use std::sync::Arc;

use super::*;
use crate::db::fake::{self, FakeSource};
use crate::db::source::LibrarySource;

struct Db {
    db: DbHandle,
    _dir: tempfile::TempDir,
}

fn open() -> Db {
    let dir = tempfile::tempdir().unwrap();
    let db = DbHandle::open(dir.path().join("library.db")).unwrap();
    Db { db, _dir: dir }
}

async fn sync(db: &DbHandle, src: &Arc<FakeSource>, full: bool) {
    db.sync_once(src.clone() as Arc<dyn LibrarySource>, full).await.unwrap();
}

fn gone(db: &DbHandle) -> Vec<GoneSong> {
    db.read(|c| list(c, now_s())).unwrap()
}

fn line(db: &DbHandle) -> Safety {
    db.read(|c| safety(c, now_s())).unwrap()
}

#[tokio::test]
async fn songs_that_leave_the_server_are_listed_until_looked_at() {
    let t = open();
    let src = Arc::new(FakeSource::new(fake::generated(3, 2, 5)));
    sync(&t.db, &src, false).await;
    assert_eq!(line(&t.db), Safety::default(), "nothing gone yet");

    let (title, album) = {
        let mut l = src.lib.lock();
        let tr = l.tracks.remove(0);
        (tr.title, tr.album_title)
    };
    sync(&t.db, &src, false).await;
    let g = gone(&t.db);
    assert_eq!(g.len(), 1);
    assert_eq!(g[0].title, title);
    assert_eq!(g[0].album_title, album);
    assert!(!g[0].seen);
    assert_eq!(line(&t.db), Safety { songs: 1, playlists: 0 });

    t.db.write(|c| mark_seen(c)).unwrap();
    assert_eq!(line(&t.db), Safety::default(), "looked at: the line is fine again");
    assert_eq!(gone(&t.db).len(), 1, "still listed for 30 days");
    assert!(gone(&t.db)[0].seen);
}

#[tokio::test]
async fn a_full_pass_records_what_it_removes() {
    let t = open();
    let src = Arc::new(FakeSource::new(fake::generated(3, 2, 5)));
    sync(&t.db, &src, false).await;
    {
        let mut l = src.lib.lock();
        let al = l.albums.remove(0);
        l.tracks.retain(|x| x.album_id != al.id);
    }
    sync(&t.db, &src, true).await;
    assert_eq!(gone(&t.db).len(), 5);
    assert_eq!(line(&t.db).songs, 5);
}

#[tokio::test]
async fn a_song_replaced_by_a_new_copy_is_not_gone() {
    let t = open();
    let src = Arc::new(FakeSource::new(fake::generated(2, 1, 3)));
    sync(&t.db, &src, false).await;
    {
        // A better copy: same song and album, new id (what an upgrade does).
        let mut l = src.lib.lock();
        let mut tr = l.tracks.remove(0);
        tr.id = format!("{}9", tr.id);
        tr.part_key = format!("/library/parts/{}/1/file.flac", tr.id);
        l.updated.insert(tr.id.clone(), now_s());
        l.tracks.push(tr);
    }
    sync(&t.db, &src, false).await;
    assert!(gone(&t.db).is_empty(), "the song is still there");
    assert_eq!(line(&t.db), Safety::default());
}

#[tokio::test]
async fn a_held_back_mass_delete_records_nothing() {
    let t = open();
    let src = Arc::new(FakeSource::new(fake::generated(12, 5, 20)));
    sync(&t.db, &src, false).await;
    src.lib.lock().tracks.truncate(100);
    sync(&t.db, &src, false).await;
    assert!(gone(&t.db).is_empty(), "a short answer from the server isn't music gone");
    sync(&t.db, &src, false).await;
    assert_eq!(gone(&t.db).len(), 1100, "the same drop twice is real, and listed");
}

#[test]
fn old_rows_are_dropped_after_30_days() {
    let t = open();
    let now = now_s();
    t.db
        .write(|c| {
            c.execute(
                "INSERT INTO tracks_gone (track_id, title, album_id, album_title, artist_title, gone_at) VALUES ('a', 'Old', 'x', 'Al', 'Ar', ?1), ('b', 'New', 'x', 'Al', 'Ar', ?2)",
                params![now - KEEP_S - 10, now - 10],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(gone(&t.db).len(), 1, "the list hides old rows");
    assert_eq!(t.db.write(|c| reconcile(c, now)).unwrap(), 1);
    assert_eq!(t.db.read(|c| Ok(c.query_row("SELECT count(*) FROM tracks_gone", [], |r| r.get::<_, i64>(0))?)).unwrap(), 1);
}

#[test]
fn only_this_weeks_unseen_count_on_the_line() {
    let t = open();
    let now = now_s();
    t.db
        .write(|c| {
            c.execute(
                "INSERT INTO tracks_gone (track_id, title, album_id, album_title, artist_title, gone_at) VALUES ('a', 'Old', 'x', 'Al', 'Ar', ?1), ('b', 'New', 'x', 'Al', 'Ar', ?2)",
                params![now - FRESH_S - 10, now - 10],
            )?;
            c.execute(
                "INSERT INTO playlist_trash (playlist_id, title, track_ids, gone, deleted_at) VALUES ('p1', 'Road', '[\"1\"]', 1, ?1), ('p2', 'Mine', '[\"1\"]', 0, ?1)",
                [now - 10],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(line(&t.db), Safety { songs: 1, playlists: 1 }, "a playlist deleted here isn't news");
    t.db.write(|c| mark_seen(c)).unwrap();
    assert_eq!(line(&t.db), Safety::default());
}

#[test]
fn a_new_library_forgets_what_the_old_one_lost() {
    let t = open();
    t.db
        .write(|c| {
            c.execute("INSERT INTO tracks_gone (track_id, title, album_id, album_title, artist_title, gone_at) VALUES ('a', 'X', 'x', 'Al', 'Ar', 1)", [])?;
            let tx = c.transaction()?;
            crate::db::store::wipe_library(&tx)?;
            tx.commit()?;
            Ok(())
        })
        .unwrap();
    assert_eq!(t.db.read(|c| Ok(c.query_row("SELECT count(*) FROM tracks_gone", [], |r| r.get::<_, i64>(0))?)).unwrap(), 0);
}

#[tokio::test]
async fn a_same_named_song_on_an_old_album_does_not_hide_a_loss() {
    let t = open();
    let src = Arc::new(FakeSource::new(fake::generated(1, 2, 3)));
    {
        // Both albums have an "Intro".
        let mut l = src.lib.lock();
        let firsts: Vec<usize> = l.tracks.iter().enumerate().filter(|(_, x)| x.track_number == 1).map(|(i, _)| i).collect();
        for i in firsts {
            l.tracks[i].title = "Intro".into();
        }
    }
    sync(&t.db, &src, false).await;
    {
        let mut l = src.lib.lock();
        let i = l.tracks.iter().position(|x| x.title == "Intro").unwrap();
        l.tracks.remove(i);
    }
    sync(&t.db, &src, false).await;
    let g = gone(&t.db);
    assert_eq!(g.len(), 1, "the other album's Intro is old, so this one is really gone");
    assert_eq!(g[0].title, "Intro");
}

#[tokio::test]
async fn a_song_back_on_a_new_album_by_the_same_artist_is_not_gone() {
    let t = open();
    let src = Arc::new(FakeSource::new(fake::generated(1, 1, 3)));
    sync(&t.db, &src, false).await;
    {
        // The song left its album and came back on a new edition, just added.
        let mut l = src.lib.lock();
        let tr = l.tracks.remove(0);
        let ar = l.artists[0].clone();
        let mut al = fake::album("8001", "Deluxe Edition", &ar, 2026, None, &[]);
        al.added_at = now_s();
        let back = fake::track("8002", &tr.title, &al, 1, 1);
        l.updated.insert("8001".into(), now_s());
        l.updated.insert("8002".into(), now_s());
        l.albums.push(al);
        l.tracks.push(back);
    }
    sync(&t.db, &src, false).await;
    assert!(gone(&t.db).is_empty());
}

/// Replace the first song with a new copy under a new id, `longer_ms` longer.
fn new_copy(src: &Arc<FakeSource>, longer_ms: u64) -> (String, String) {
    let mut l = src.lib.lock();
    let mut tr = l.tracks.remove(0);
    let old = tr.id.clone();
    tr.id = format!("{}9", tr.id);
    tr.part_key = format!("/library/parts/{}/1/file.flac", tr.id);
    tr.duration_ms += longer_ms;
    l.updated.insert(tr.id.clone(), now_s());
    let new = tr.id.clone();
    l.tracks.push(tr);
    (old, new)
}

fn lyrics_work(db: &DbHandle, id: &str, own: bool) {
    let id = id.to_string();
    db.write(move |c| {
        c.execute("INSERT INTO user_lyrics (track_id, body, prefer, updated_at, auto) VALUES (?1, 'words', 1, 5, ?2)", params![id, (!own).then_some("turbo")])?;
        c.execute("INSERT INTO lyrics_choice (track_id, pick, offset_ms, updated_at) VALUES (?1, 'lrclib:7', 1500, 5)", params![id])?;
        c.execute("INSERT INTO lyrics_auto_heard (track_id, heard) VALUES (?1, 4)", params![id])?;
        c.execute("INSERT INTO lyrics_auto_tried (track_id, model, heard) VALUES (?1, 'turbo', 2)", params![id])?;
        Ok(())
    })
    .unwrap();
}

fn carried(db: &DbHandle, id: &str) -> (Option<Option<String>>, Option<(String, i64)>, bool) {
    let id = id.to_string();
    db.read(move |c| {
        let words = c.query_row("SELECT auto FROM user_lyrics WHERE track_id = ?1", [&id], |r| r.get::<_, Option<String>>(0)).ok();
        let choice = c.query_row("SELECT pick, offset_ms FROM lyrics_choice WHERE track_id = ?1", [&id], |r| Ok((r.get(0)?, r.get(1)?))).ok();
        let noted = |table: &str| c.query_row(&format!("SELECT 1 FROM {table} WHERE track_id = ?1"), [&id], |_| Ok(())).is_ok();
        let heard = noted("lyrics_auto_heard");
        assert_eq!(noted("lyrics_auto_tried"), heard, "how it was tried goes with how it was heard");
        Ok((words, choice, heard))
    })
    .unwrap()
}

#[tokio::test]
async fn lyrics_follow_a_song_the_server_gave_a_new_id() {
    let t = open();
    let src = Arc::new(FakeSource::new(fake::generated(3, 2, 5)));
    sync(&t.db, &src, false).await;
    let first = src.lib.lock().tracks[0].id.clone();
    // Written down from the file, with a pick and the timing moved.
    lyrics_work(&t.db, &first, false);
    let (_, new) = new_copy(&src, 300);
    sync(&t.db, &src, false).await;
    assert_eq!(carried(&t.db, &new), (Some(Some("turbo".into())), Some(("lrclib:7".into(), 1500)), true), "the same recording keeps everything");
}

#[tokio::test]
async fn a_different_length_copy_keeps_the_listeners_own_words_and_pick_but_not_timing() {
    let t = open();
    let src = Arc::new(FakeSource::new(fake::generated(3, 2, 5)));
    sync(&t.db, &src, false).await;
    let first = src.lib.lock().tracks[0].id.clone();
    lyrics_work(&t.db, &first, true);
    let (_, new) = new_copy(&src, 20_000);
    sync(&t.db, &src, false).await;
    assert_eq!(carried(&t.db, &new), (Some(None), Some(("lrclib:7".into(), 0)), false));
}

#[tokio::test]
async fn words_written_down_from_another_length_are_written_down_again() {
    let t = open();
    let src = Arc::new(FakeSource::new(fake::generated(3, 2, 5)));
    sync(&t.db, &src, false).await;
    let first = src.lib.lock().tracks[0].id.clone();
    lyrics_work(&t.db, &first, false);
    let (_, new) = new_copy(&src, 20_000);
    sync(&t.db, &src, false).await;
    let (words, _, heard) = carried(&t.db, &new);
    assert_eq!((words, heard), (None, false));
}

#[tokio::test]
async fn the_new_copys_own_lyrics_work_is_never_replaced() {
    let t = open();
    let src = Arc::new(FakeSource::new(fake::generated(3, 2, 5)));
    sync(&t.db, &src, false).await;
    let first = src.lib.lock().tracks[0].id.clone();
    lyrics_work(&t.db, &first, true);
    let new = format!("{first}9");
    t.db.write({
        let new = new.clone();
        move |c| {
            c.execute("INSERT INTO lyrics_choice (track_id, pick, offset_ms, updated_at) VALUES (?1, 'server', -500, 9)", params![new])?;
            Ok(())
        }
    })
    .unwrap();
    new_copy(&src, 0);
    sync(&t.db, &src, false).await;
    assert_eq!(carried(&t.db, &new).1, Some(("server".into(), -500)));
}

#[test]
fn a_song_gone_before_lengths_were_kept_still_takes_its_own_lyrics() {
    let t = open();
    t.db.write(|c| {
        c.execute_batch(
            "INSERT INTO tracks (id, title, album_id, album_title, artist_id, artist_title, duration_ms, part_key)
               VALUES ('n2', 'Song', 'al', 'Album', 'a', 'Band', 200000, '/p/n2');
             INSERT INTO tracks_gone (track_id, title, album_id, album_title, artist_title, gone_at, duration_ms)
               VALUES ('n1', 'Song', 'al', 'Album', 'Band', 1, NULL);
             INSERT INTO user_lyrics (track_id, body, prefer, updated_at) VALUES ('n1', 'my words', 1, 5);",
        )?;
        Ok(())
    })
    .unwrap();
    assert_eq!(t.db.write(|c| carry_lyrics(c)).unwrap(), 1);
    assert_eq!(carried(&t.db, "n2").0, Some(None));
}
