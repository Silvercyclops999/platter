//! Songs taken off in the account: what's taken off here, what never is,
//! and what asks first.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use rusqlite::params;

use super::bring::{Bring, BringDeps, Getter, LeftOut, Picked, Server, Stray, mark_brought};
use super::{Parsed, PlaylistIn, SongIn, leaving, store};
use crate::db::DbHandle;
use crate::error::{AppError, AppResult};
use crate::identity::index;
use crate::lidarr::waves::QueuedGet;

const SRC: &str = "streaming-account";

fn tid(n: usize) -> String {
    format!("aaaaaaaa:{n}")
}

/// Likes go in the library as the app's do; playlists are kept here.
struct Fake {
    db: DbHandle,
    lists: Mutex<HashMap<String, Vec<String>>>,
    down: Mutex<bool>,
    unliked: Mutex<Vec<String>>,
}

impl Fake {
    fn rate(&self, ids: &[String], stars: Option<f64>) -> AppResult<Vec<String>> {
        if *self.down.lock() {
            return Err(AppError::Network("away".into()));
        }
        self.db.write(|c| {
            let mut changed = Vec::new();
            for id in ids {
                if c.execute("UPDATE tracks SET user_rating = ?2 WHERE id = ?1 AND user_rating IS NOT ?2", params![id, stars])? > 0 {
                    changed.push(id.clone());
                }
            }
            Ok(changed)
        })
    }
}

#[async_trait]
impl Server for Fake {
    async fn like(&self, ids: Vec<String>) -> AppResult<Vec<String>> {
        self.rate(&ids, Some(10.0))
    }
    async fn unlike(&self, ids: Vec<String>) -> AppResult<()> {
        self.rate(&ids, None)?;
        self.unliked.lock().extend(ids);
        Ok(())
    }
    async fn create(&self, name: &str, ids: Vec<String>) -> AppResult<String> {
        self.lists.lock().insert(name.into(), ids);
        Ok(name.into())
    }
    async fn add(&self, id: &str, ids: Vec<String>) -> AppResult<()> {
        self.lists.lock().get_mut(id).ok_or_else(|| AppError::NotFound("playlist".into()))?.extend(ids);
        Ok(())
    }
    async fn take(&self, id: &str, ids: Vec<String>) -> AppResult<()> {
        let mut lists = self.lists.lock();
        let l = lists.get_mut(id).ok_or_else(|| AppError::NotFound("playlist".into()))?;
        for id in ids {
            if let Some(i) = l.iter().position(|x| *x == id) {
                l.remove(i);
            }
        }
        Ok(())
    }
}

struct NoLidarr;

#[async_trait]
impl Getter for NoLidarr {
    fn waiting(&self) -> Vec<QueuedGet> {
        Vec::new()
    }
    fn ready(&self) -> bool {
        false
    }
    fn practice_until(&self) -> Option<i64> {
        None
    }
    async fn left_out(&self) -> AppResult<LeftOut> {
        Ok(LeftOut::default())
    }
    fn unqueue(&self, _: &str) -> AppResult<bool> {
        Ok(false)
    }
    fn unqueue_left_out(&self, _: &LeftOut) -> AppResult<Vec<String>> {
        Ok(Vec::new())
    }
    fn strays(&self, _: &[String]) -> HashMap<String, Stray> {
        HashMap::new()
    }
    async fn pick(&self, _: &str, _: &str, _: &LeftOut) -> AppResult<Picked> {
        Ok(Picked::None(String::new()))
    }
    fn enqueue(&self, _: Vec<QueuedGet>) -> AppResult<()> {
        Ok(())
    }
    fn refused(&self) -> HashMap<String, String> {
        HashMap::new()
    }
}

struct World {
    _dir: tempfile::TempDir,
    db: DbHandle,
    server: Arc<Fake>,
    bring: Bring,
}

fn title(n: usize) -> String {
    // Words, not numbers, so no two fold alike.
    let letter = |i: usize| char::from(b'a' + i as u8);
    format!("Song {}{}", letter(n / 26), letter(n % 26))
}

fn one(n: usize) -> SongIn {
    SongIn { artist: "Low Tide".into(), title: title(n), album: Some("Shoreline".into()), duration_ms: Some(200_000), service_id: Some(format!("x:track:{n}")), ..Default::default() }
}

/// A library of 60 songs, with the account brought over.
fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let db = DbHandle::open(dir.path().join("t.db")).unwrap();
    db.write(|c| {
        c.execute(
            "INSERT INTO albums (id, title, sort_title, artist_id, artist_title, track_count, src, matched, subformats)
             VALUES ('aaaaaaaa:al', 'Shoreline', 'Shoreline', 'aaaaaaaa:ar', 'Low Tide', 60, 'aaaaaaaa', 1, '[]')",
            [],
        )?;
        for n in 0..60 {
            c.execute(
                "INSERT INTO tracks (id, title, album_id, album_title, artist_id, artist_title, duration_ms, part_key, src)
                 VALUES (?1, ?2, 'aaaaaaaa:al', 'Shoreline', 'aaaaaaaa:ar', 'Low Tide', 200000, ?3, 'aaaaaaaa')",
                params![tid(n), title(n), format!("/p/{n}")],
            )?;
        }
        index::rebuild(c)?;
        mark_brought(c, SRC, 1)
    })
    .unwrap();
    let server = Arc::new(Fake { db: db.clone(), lists: Default::default(), down: Mutex::new(false), unliked: Default::default() });
    let bring = Bring::new(BringDeps { db: db.clone(), server: server.clone(), getter: Arc::new(NoLidarr), clock_ms: Arc::new(|| 1_000) });
    World { _dir: dir, db, server, bring }
}

impl World {
    /// A read of the account with these liked songs and this "Road Trip".
    fn read_as(&self, liked: Vec<SongIn>, list: Vec<SongIn>) {
        let parsed = Parsed { liked: Some(liked), playlists: vec![PlaylistIn { name: "Road Trip".into(), songs: list }], ..Default::default() };
        let p = self.db.read(|c| store::prepare(c, SRC, parsed, self.db.source_ranks())).unwrap();
        self.db
            .write(|c| {
                let was = leaving::before(c, SRC, &[store::name_key("Road Trip")], true)?;
                store::write(c, SRC, None, p, false, 1_000)?;
                leaving::note(c, &was, 1_000)
            })
            .unwrap();
    }

    async fn account(&self, liked: impl IntoIterator<Item = usize>, list: impl IntoIterator<Item = usize>) {
        self.read_as(liked.into_iter().map(one).collect(), list.into_iter().map(one).collect());
        let _ = self.bring.send().await;
    }

    fn likes(&self) -> usize {
        self.db.read(|c| Ok(c.query_row("SELECT count(*) FROM tracks WHERE user_rating = 10", [], |r| r.get::<_, i64>(0))?)).unwrap() as usize
    }

    fn list(&self) -> usize {
        self.server.lists.lock()["Road Trip"].len()
    }

    async fn asks(&self) -> Vec<(Option<String>, u64, u64)> {
        self.bring.status().await.unwrap().leaving.into_iter().map(|l| (l.name, l.songs, l.of)).collect()
    }
}

#[tokio::test]
async fn songs_taken_off_there_are_taken_off_here() {
    let w = world();
    w.account(0..20, 20..40).await;
    assert_eq!((w.likes(), w.list()), (20, 20));
    w.account(1..20, 21..40).await;
    assert_eq!((w.likes(), w.list()), (19, 19));
    assert_eq!(*w.server.unliked.lock(), [tid(0)]);
    assert!(w.asks().await.is_empty());
    // Back there, back here.
    w.account(0..20, 20..40).await;
    assert_eq!((w.likes(), w.list()), (20, 20));
}

#[tokio::test]
async fn a_song_liked_here_first_stays_liked() {
    let w = world();
    w.server.rate(&[tid(0)], Some(10.0)).unwrap();
    w.account(0..20, 20..22).await;
    // And one given other stars since is the user's own.
    w.server.rate(&[tid(1)], Some(8.0)).unwrap();
    w.account(2..20, 20..22).await;
    assert!(w.server.unliked.lock().is_empty());
    assert!(w.asks().await.is_empty());
    assert_eq!(w.db.read(|c| Ok(c.query_row("SELECT count(*) FROM import_bring_leaving", [], |r| r.get::<_, i64>(0))?)).unwrap(), 0, "settled");
}

#[tokio::test]
async fn more_than_a_tenth_asks_first() {
    let w = world();
    w.account(0..40, 40..50).await;
    w.account(5..40, 40..50).await;
    assert_eq!(w.likes(), 40, "five of forty waits");
    assert_eq!(w.asks().await, [(None, 5, 40)]);
    let st = w.bring.settle(format!("liked:{SRC}"), true).await.unwrap();
    assert!(st.leaving.is_empty());
    assert_eq!((w.likes(), st.sent.removed), (35, 5));
}

#[tokio::test]
async fn a_no_keeps_them_for_good() {
    let w = world();
    w.account(0..10, 20..40).await;
    w.account(0..10, 30..40).await;
    assert_eq!(w.asks().await, [(Some("Road Trip".into()), 10, 20)]);
    w.bring.settle(format!("pl:{SRC}:{}", store::name_key("Road Trip")), false).await.unwrap();
    assert!(w.asks().await.is_empty());
    w.account(0..10, 30..40).await;
    w.account(0..10, 31..40).await;
    assert_eq!(w.list(), 19, "the ten stay, and the next one still goes");
}

#[tokio::test]
async fn an_emptied_list_takes_nothing_by_itself() {
    let w = world();
    w.account(0..30, 30..50).await;
    w.account([], []).await;
    assert_eq!((w.likes(), w.list()), (30, 20));
    assert_eq!(w.asks().await.len(), 2);
}

#[tokio::test]
async fn a_song_renamed_there_stays() {
    let w = world();
    w.account(0..20, 20..22).await;
    let mut now: Vec<SongIn> = (0..20).map(one).collect();
    now[0].title = "Something Else Entirely".into();
    w.read_as(now, (20..22).map(one).collect());
    w.bring.send().await.unwrap();
    assert_eq!(w.likes(), 20);
}

#[tokio::test]
async fn a_song_another_source_still_likes_stays() {
    let w = world();
    w.account(0..20, 20..22).await;
    let parsed = Parsed { liked: Some(vec![one(0)]), ..Default::default() };
    let p = w.db.read(|c| store::prepare(c, "lists", parsed, w.db.source_ranks())).unwrap();
    w.db.write(|c| {
        store::write(c, "lists", None, p, true, 1_000)?;
        mark_brought(c, "lists", 1)
    })
    .unwrap();
    w.account(1..20, 20..22).await;
    assert_eq!(w.likes(), 20);
}

#[tokio::test]
async fn offline_they_go_on_the_next_look() {
    let w = world();
    w.account(0..20, 20..22).await;
    *w.server.down.lock() = true;
    w.account(1..20, 20..22).await;
    assert_eq!(w.likes(), 20);
    *w.server.down.lock() = false;
    w.bring.pass().await;
    assert_eq!(w.likes(), 19);
}

#[tokio::test]
async fn a_playlist_deleted_here_stays_deleted() {
    let w = world();
    w.account(0..2, 20..40).await;
    w.server.lists.lock().clear();
    w.account(0..2, 21..40).await;
    w.account(0..2, 20..40).await;
    assert!(w.server.lists.lock().is_empty());
}

#[tokio::test]
async fn off_nothing_is_taken_off_or_asked() {
    let w = world();
    let mut s = crate::settings::load(&w.db);
    s.streaming_remove = false;
    crate::settings::save(&w.db, &s).unwrap();
    w.account(0..20, 20..40).await;
    w.account(1..20, 30..40).await;
    assert_eq!((w.likes(), w.list()), (20, 20));
    assert!(w.asks().await.is_empty());
}

#[test]
fn the_limit_is_a_tenth_and_at_least_one() {
    assert_eq!([0, 5, 10, 11, 200].map(leaving::limit), [1, 1, 1, 2, 20]);
}
