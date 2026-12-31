//! Songs kept on the Apple Watch, the phone's side: which items are kept,
//! and the plan of what goes to the watch (plain logic, tested).
//!
//! An item kept on the watch is also downloaded on the phone; the watch
//! gets the phone's files as they land, up to the room setting. The plan is
//! a manifest the watch keeps: the items with their songs in order, and each
//! song's details. The watch deletes any file no item names.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::audio::source::{ContextKind, PlayContext};
use crate::carplay::CarAction;
use crate::db::store::{kv_get, kv_set};
use crate::downloads::{ItemKey, ItemKind};
use crate::error::AppResult;

/// The kept items, in the order they were kept (kv, JSON list).
pub const KEY_KEPT: &str = "watch.kept";
/// File types the watch plays as they are.
pub const WATCH_PLAYS: [&str; 8] = ["mp3", "m4a", "aac", "flac", "wav", "aif", "aiff", "caf"];
const GB: u64 = 1024 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Kept {
    pub kind: ItemKind,
    pub id: String,
    pub title: String,
}

impl Kept {
    pub fn key(&self) -> ItemKey {
        ItemKey::new(self.kind, &self.id)
    }

    fn same(&self, kind: ItemKind, id: &str) -> bool {
        self.kind == kind && self.id == id
    }
}

pub fn load(c: &Connection) -> AppResult<Vec<Kept>> {
    Ok(kv_get(c, KEY_KEPT)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default())
}

fn save(c: &Connection, kept: &[Kept]) -> AppResult<()> {
    kv_set(c, KEY_KEPT, &serde_json::to_string(kept).unwrap_or_else(|_| "[]".into()))
}

/// Keeps an item; already kept, it stays where it was. True when it's new.
pub fn keep(c: &Connection, item: Kept) -> AppResult<bool> {
    let mut kept = load(c)?;
    if kept.iter().any(|k| k.same(item.kind, &item.id)) {
        return Ok(false);
    }
    kept.push(item);
    save(c, &kept)?;
    Ok(true)
}

/// Takes an item off the watch. True when it was kept.
pub fn unkeep(c: &Connection, kind: ItemKind, id: &str) -> AppResult<bool> {
    let mut kept = load(c)?;
    let before = kept.len();
    kept.retain(|k| !k.same(kind, id));
    if kept.len() == before {
        return Ok(false);
    }
    save(c, &kept)?;
    Ok(true)
}

/// The download item a Library row's action plays, when it can be kept:
/// an album, a playlist, a mix or Liked songs.
pub fn keepable(action: &CarAction) -> Option<(ItemKind, String)> {
    let ctx: &PlayContext = match action {
        CarAction::Play(c) | CarAction::Shuffle(c) => c,
        CarAction::Start { context, .. } => context,
        _ => return None,
    };
    // A context narrowed to some of its songs isn't the whole item.
    if ctx.track_ids.is_some() {
        return None;
    }
    let id = ctx.id.clone().unwrap_or_default();
    match ctx.kind {
        ContextKind::Album if !id.is_empty() => Some((ItemKind::Album, id)),
        ContextKind::Playlist if !id.is_empty() => Some((ItemKind::Playlist, id)),
        ContextKind::Mix if !id.is_empty() => Some((ItemKind::Mix, id)),
        ContextKind::Liked => Some((ItemKind::Liked, String::new())),
        _ => None,
    }
}

/// A file the phone has for a song.
#[derive(Debug, Clone, PartialEq)]
pub struct SongFile {
    pub path: PathBuf,
    pub size: u64,
}

impl SongFile {
    pub fn ext(&self) -> String {
        self.path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
    }

    fn plays_on_watch(&self) -> bool {
        WATCH_PLAYS.contains(&self.ext().as_str())
    }
}

/// What the watch shows for a song.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SongMeta {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u64,
    pub cover_key: Option<String>,
    pub liked: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestItem {
    pub kind: ItemKind,
    pub id: String,
    pub title: String,
    /// The item's songs that go to the watch, in the item's order.
    pub songs: Vec<String>,
    /// All its songs.
    pub total: usize,
    /// Not downloaded on the phone yet.
    pub waiting: usize,
    /// In a file type the watch can't play.
    pub unplayable: usize,
    /// Past the room on the watch.
    pub no_room: usize,
    pub cover_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestSong {
    pub id: String,
    #[serde(flatten)]
    pub meta: SongMeta,
    /// The file's type, as its extension ("mp3", "m4a"...).
    pub ext: String,
    pub size: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub rev: u64,
    pub items: Vec<ManifestItem>,
    pub songs: Vec<ManifestSong>,
    /// Small JPEG covers by cover key, base64. Filled in after the plan.
    pub covers: BTreeMap<String, String>,
}

impl Manifest {
    /// The songs the watch should get, with their files.
    pub fn song_ids(&self) -> HashSet<&str> {
        self.songs.iter().map(|s| s.id.as_str()).collect()
    }

    /// Cover keys the watch shows: each item's and each song's.
    pub fn cover_keys(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        self.items
            .iter()
            .filter_map(|i| i.cover_key.clone())
            .chain(self.songs.iter().filter_map(|s| s.meta.cover_key.clone()))
            .filter(|k| seen.insert(k.clone()))
            .collect()
    }
}

/// Room on the watch, in bytes.
pub fn room_bytes(gb: u32) -> u64 {
    u64::from(gb.max(1)) * GB
}

/// What goes to the watch: the kept items in order, each song once, only
/// files the phone has and the watch plays, until the room is used.
/// Returns the manifest and each song's file.
pub fn plan(
    rev: u64,
    kept: &[Kept],
    songs_of: impl Fn(&Kept) -> Vec<String>,
    file_of: impl Fn(&str) -> Option<SongFile>,
    meta_of: impl Fn(&str) -> Option<SongMeta>,
    item_cover: impl Fn(&Kept) -> Option<String>,
    room: u64,
) -> (Manifest, BTreeMap<String, SongFile>) {
    let mut m = Manifest { rev, ..Default::default() };
    let mut files: BTreeMap<String, SongFile> = BTreeMap::new();
    let mut used = 0u64;
    for k in kept {
        let ids = songs_of(k);
        let mut item = ManifestItem {
            kind: k.kind,
            id: k.id.clone(),
            title: k.title.clone(),
            songs: Vec::new(),
            total: ids.len(),
            waiting: 0,
            unplayable: 0,
            no_room: 0,
            cover_key: item_cover(k),
        };
        let mut seen = HashSet::new();
        for id in ids {
            if !seen.insert(id.clone()) {
                continue;
            }
            if files.contains_key(&id) {
                item.songs.push(id);
                continue;
            }
            let Some(file) = file_of(&id) else {
                item.waiting += 1;
                continue;
            };
            if !file.plays_on_watch() {
                item.unplayable += 1;
                continue;
            }
            if used + file.size > room {
                item.no_room += 1;
                continue;
            }
            used += file.size;
            let meta = meta_of(&id).unwrap_or_default();
            m.songs.push(ManifestSong { id: id.clone(), meta, ext: file.ext(), size: file.size });
            files.insert(id.clone(), file);
            item.songs.push(id);
        }
        if item.cover_key.is_none() {
            item.cover_key = item.songs.first().and_then(|id| m.songs.iter().find(|s| &s.id == id)).and_then(|s| s.meta.cover_key.clone());
        }
        m.items.push(item);
    }
    (m, files)
}

/// Songs to send now: in the plan, not on the watch, not on their way.
pub fn to_send<'a>(m: &'a Manifest, have: &HashSet<String>, sending: &HashSet<String>) -> Vec<&'a str> {
    m.songs.iter().map(|s| s.id.as_str()).filter(|id| !have.contains(*id) && !sending.contains(*id)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_in_memory() -> rusqlite::Result<Connection> {
        let mut c = Connection::open_in_memory()?;
        crate::db::schema::migrate(&mut c).unwrap();
        Ok(c)
    }

    fn kept(kind: ItemKind, id: &str) -> Kept {
        Kept { kind, id: id.into(), title: format!("{id} title") }
    }

    fn file(name: &str, size: u64) -> SongFile {
        SongFile { path: PathBuf::from(format!("/d/{name}")), size }
    }

    fn meta(id: &str) -> Option<SongMeta> {
        Some(SongMeta { title: format!("song {id}"), cover_key: Some(format!("/c/{id}")), ..Default::default() })
    }

    #[test]
    fn keeping_twice_keeps_once_and_removing_takes_it_off() {
        let c = open_in_memory().unwrap();
        assert!(keep(&c, kept(ItemKind::Playlist, "9")).unwrap());
        assert!(!keep(&c, kept(ItemKind::Playlist, "9")).unwrap());
        assert!(keep(&c, kept(ItemKind::Liked, "")).unwrap());
        assert_eq!(load(&c).unwrap().len(), 2);
        assert!(unkeep(&c, ItemKind::Playlist, "9").unwrap());
        assert!(!unkeep(&c, ItemKind::Playlist, "9").unwrap());
        assert_eq!(load(&c).unwrap(), vec![kept(ItemKind::Liked, "")]);
    }

    #[test]
    fn a_damaged_kept_list_reads_as_empty() {
        let c = open_in_memory().unwrap();
        kv_set(&c, KEY_KEPT, "not json").unwrap();
        assert!(load(&c).unwrap().is_empty());
    }

    #[test]
    fn only_whole_albums_playlists_mixes_and_liked_can_be_kept() {
        let ctx = |kind, id: Option<&str>, tracks: Option<Vec<String>>| PlayContext { kind, id: id.map(str::to_string), track_ids: tracks };
        assert_eq!(keepable(&CarAction::Play(ctx(ContextKind::Album, Some("5"), None))), Some((ItemKind::Album, "5".into())));
        assert_eq!(keepable(&CarAction::Shuffle(ctx(ContextKind::Playlist, Some("7"), None))), Some((ItemKind::Playlist, "7".into())));
        assert_eq!(keepable(&CarAction::Play(ctx(ContextKind::Mix, Some("m1"), None))), Some((ItemKind::Mix, "m1".into())));
        assert_eq!(keepable(&CarAction::Play(ctx(ContextKind::Liked, Some("liked"), None))), Some((ItemKind::Liked, String::new())));
        assert_eq!(
            keepable(&CarAction::Start { context: ctx(ContextKind::Album, Some("5"), None), shuffle: false }),
            Some((ItemKind::Album, "5".into()))
        );
        assert_eq!(keepable(&CarAction::Play(ctx(ContextKind::Album, Some("5"), Some(vec!["1".into()])))), None, "one side only");
        assert_eq!(keepable(&CarAction::Play(ctx(ContextKind::Artist, Some("3"), None))), None);
        assert_eq!(keepable(&CarAction::ShuffleLibrary), None);
    }

    #[test]
    fn songs_go_in_item_order_once_and_waiting_ones_are_counted() {
        let k = [kept(ItemKind::Playlist, "p"), kept(ItemKind::Album, "a")];
        let songs = |k: &Kept| if k.id == "p" { vec!["1".into(), "2".into(), "3".into()] } else { vec!["3".into(), "4".into()] };
        let files = |id: &str| (id != "2").then(|| file(&format!("{id}.mp3"), 10));
        let (m, f) = plan(1, &k, songs, files, meta, |_| None, 1000);
        assert_eq!(m.items[0].songs, vec!["1", "3"]);
        assert_eq!((m.items[0].total, m.items[0].waiting), (3, 1));
        assert_eq!(m.items[1].songs, vec!["3", "4"], "a song in two items is one file");
        assert_eq!(m.songs.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), vec!["1", "3", "4"]);
        assert_eq!(f.len(), 3);
        assert_eq!(m.items[0].cover_key.as_deref(), Some("/c/1"), "an item without a cover shows its first song's");
        assert_eq!(m.cover_keys(), vec!["/c/1", "/c/3", "/c/4"]);
    }

    #[test]
    fn the_plan_stops_at_the_room() {
        let k = [kept(ItemKind::Playlist, "p")];
        let songs = |_: &Kept| (1..=5).map(|i| i.to_string()).collect();
        let (m, _) = plan(1, &k, songs, |id| Some(file(&format!("{id}.m4a"), 30)), meta, |_| None, 100);
        assert_eq!(m.items[0].songs.len(), 3);
        assert_eq!(m.items[0].no_room, 2);
        assert!(m.songs.iter().map(|s| s.size).sum::<u64>() <= 100);
    }

    #[test]
    fn a_file_the_watch_cant_play_is_left_out() {
        let k = [kept(ItemKind::Album, "a")];
        let songs = |_: &Kept| vec!["1".into(), "2".into()];
        let files = |id: &str| Some(file(if id == "1" { "1.opus" } else { "2.FLAC" }, 10));
        let (m, _) = plan(1, &k, songs, files, meta, |_| None, 1000);
        assert_eq!(m.items[0].songs, vec!["2"]);
        assert_eq!(m.items[0].unplayable, 1);
        assert_eq!(m.songs[0].ext, "flac");
    }

    #[test]
    fn only_songs_the_watch_lacks_and_not_on_their_way_are_sent() {
        let k = [kept(ItemKind::Liked, "")];
        let songs = |_: &Kept| vec!["1".into(), "2".into(), "3".into()];
        let (m, _) = plan(4, &k, songs, |id| Some(file(&format!("{id}.mp3"), 1)), meta, |_| Some("/c/liked".into()), 1000);
        let have: HashSet<String> = ["1".to_string()].into();
        let sending: HashSet<String> = ["2".to_string()].into();
        assert_eq!(to_send(&m, &have, &sending), vec!["3"]);
        assert_eq!(m.items[0].cover_key.as_deref(), Some("/c/liked"));
    }

    #[test]
    fn the_manifest_reads_as_the_watch_expects() {
        let k = [kept(ItemKind::Mix, "m")];
        let (m, _) = plan(2, &k, |_| vec!["1".into()], |_| Some(file("1.mp3", 5)), meta, |_| None, 100);
        let v = serde_json::to_value(&m).unwrap();
        assert_eq!(v["rev"], 2);
        assert_eq!(v["items"][0]["kind"], "mix");
        assert_eq!(v["items"][0]["noRoom"], 0);
        assert_eq!(v["songs"][0]["title"], "song 1");
        assert_eq!(v["songs"][0]["coverKey"], "/c/1");
        assert_eq!(v["songs"][0]["durationMs"], 0);
        assert!(v["covers"].is_object());
    }

    #[test]
    fn room_is_whole_gigabytes() {
        assert_eq!(room_bytes(2), 2 * GB);
        assert_eq!(room_bytes(0), GB);
    }
}
