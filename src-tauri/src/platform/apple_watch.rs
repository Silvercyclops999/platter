//! The Apple Watch app: a remote for the iPhone.
//!
//! The watch asks with a small JSON message (`{"op": "toggle"}`) and the
//! phone answers; the phone also tells the watch what's playing whenever
//! that changes. This file is the plain part, so the tests run on any
//! computer: the requests, what the watch is told, when to tell it, and the
//! lists it shows (CarPlay's, from `carplay/mod.rs`). `apple_watch_ios.rs` holds
//! the iPhone glue, and the session itself is Swift (WatchLink.swift).

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::audio::events::PlayerStatus;
use crate::audio::queue::QueueView;
use crate::audio::source::PlayContext;
use crate::carplay::{self, CarAction, CarItem, CarList, CarRow, View};
use crate::downloads::ItemKind;
use crate::error::AppResult;

/// Bumped if what the watch is sent changes shape.
pub const VERSION: u32 = 1;
/// Covers on the watch are this many pixels square at most.
pub const COVER_SIDE: u32 = 200;
/// Songs Up next shows.
pub const QUEUE_MAX: usize = 25;
/// Playlists in Library.
pub const PLAYLISTS_MAX: usize = 25;
/// A playing song whose start moved by more than this was seeked.
const SEEK_SLACK_MS: u64 = 3_000;

/// Said when the app is still starting; the watch asks again shortly.
pub const STARTING: &str = "starting";
/// The answer to a button press: nothing to show yet.
pub const NOTHING: &str = "{}";
pub const OLD_KEY: &str = "That list changed. Open Library again.";
pub const WONT_PLAY: &str = "Couldn't play that.";
pub const CANT_KEEP: &str = "That can't be kept on the watch.";

/// What the watch can ask.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum Request {
    State,
    Toggle,
    Next,
    Previous,
    /// Likes the playing song, or takes the like back.
    Like,
    Queue,
    /// Plays this Up next entry (its queue item id).
    Jump { id: String },
    Library,
    /// Plays a Library row, by the key it was sent with.
    Play { key: String },
    /// Keeps a Library row on the watch (and downloads it on the phone).
    Keep { key: String },
    /// Takes a kept item off the watch.
    Unkeep { kind: ItemKind, id: String },
    /// The songs the watch holds, and the manifest it has.
    Have {
        #[serde(default)]
        ids: Vec<String>,
        #[serde(default)]
        rev: u64,
    },
    /// Songs played on the watch itself.
    Played { plays: Vec<WatchPlay> },
    /// A song liked (or not) on the watch itself.
    SetLike { id: String, liked: bool },
}

/// A song the watch played from its own copy.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchPlay {
    pub id: String,
    /// Unix ms.
    pub started_at: i64,
    pub listened_ms: u64,
    #[serde(default)]
    pub completed: bool,
}

impl Request {
    pub fn parse(json: &str) -> Result<Self, String> {
        serde_json::from_str(json).map_err(|e| format!("not a request: {e}"))
    }

    /// The widgets' button code for the three plain buttons, which go
    /// through the same remote so a press while the app starts waits.
    pub fn button(&self) -> Option<u8> {
        match self {
            Request::Toggle => Some(1),
            Request::Next => Some(2),
            Request::Previous => Some(3),
            _ => None,
        }
    }
}

/// An error answer.
pub fn error(message: &str) -> String {
    serde_json::json!({ "error": message }).to_string()
}

/// What the player said, the parts the watch shows (`player://state`).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Brief {
    pub status: Option<PlayerStatus>,
    pub track: Option<BriefTrack>,
    #[serde(default)]
    pub position_ms: u64,
    #[serde(default)]
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BriefTrack {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub album_title: String,
    #[serde(default)]
    pub artist_title: String,
    #[serde(default)]
    pub track_artist: Option<String>,
    #[serde(default)]
    pub thumb: Option<String>,
    #[serde(default)]
    pub duration_ms: u64,
}

impl BriefTrack {
    /// The song's own artist when it has one, else the album's.
    pub fn artist(&self) -> &str {
        self.track_artist.as_deref().filter(|a| !a.is_empty()).unwrap_or(&self.artist_title)
    }
}

/// What the watch shows. Field names are the Swift side's.
#[derive(Debug, Clone, PartialEq, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct WatchState {
    pub version: u32,
    /// There is a song: playing now, or the last one played.
    pub has_song: bool,
    /// The song is kept off the widgets and the watch by the setting.
    pub hidden: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub explicit: bool,
    pub playing: bool,
    pub liked: bool,
    /// Where the song was at `at`.
    pub position_ms: u64,
    pub duration_ms: u64,
    /// Seconds since 1970 when `position_ms` was true; a playing watch
    /// moves the line on by itself.
    pub at: f64,
    /// Names the cover sent with this state; the watch keeps the picture
    /// it has while the name stays the same.
    pub cover_key: Option<String>,
    /// Signed out on the phone: the watch says to sign in there.
    pub signed_out: bool,
}

/// What else goes into a state besides the player's own words.
#[derive(Debug, Clone, Default)]
pub struct Extra {
    pub liked: bool,
    pub explicit: bool,
    pub hidden: bool,
    pub signed_out: bool,
}

/// The state the watch is told, from the player's brief.
pub fn state_of(b: &Brief, extra: &Extra, wall_ms: u64) -> WatchState {
    let playing = matches!(b.status, Some(PlayerStatus::Playing | PlayerStatus::Buffering | PlayerStatus::Loading));
    let at = wall_ms as f64 / 1000.0;
    let Some(t) = b.track.as_ref().filter(|t| !t.title.is_empty()) else {
        return WatchState { version: VERSION, at, signed_out: extra.signed_out, ..Default::default() };
    };
    let duration_ms = if b.duration_ms > 0 { b.duration_ms } else { t.duration_ms };
    if extra.hidden {
        return WatchState {
            version: VERSION,
            has_song: true,
            hidden: true,
            playing,
            liked: extra.liked,
            at,
            signed_out: extra.signed_out,
            ..Default::default()
        };
    }
    WatchState {
        version: VERSION,
        has_song: true,
        hidden: false,
        title: t.title.clone(),
        artist: t.artist().to_string(),
        album: t.album_title.clone(),
        explicit: extra.explicit,
        playing,
        liked: extra.liked,
        position_ms: b.position_ms,
        duration_ms,
        at,
        cover_key: t.thumb.clone(),
        signed_out: extra.signed_out,
    }
}

/// Decides when the watch is told: only when what it shows would change.
/// Steady playback tells it nothing; a seek does.
#[derive(Debug, Default)]
pub struct Pusher {
    last: Option<WatchState>,
    /// The playing song's start (`at - position`), ms since 1970.
    start_ms: Option<u64>,
}

impl Pusher {
    /// Whether `next` needs sending, remembering it if so.
    pub fn should_push(&mut self, next: &WatchState) -> bool {
        let at_ms = (next.at * 1000.0) as u64;
        let start = at_ms.saturating_sub(next.position_ms);
        let changed = match &self.last {
            None => true,
            Some(last) => {
                let same = WatchState { position_ms: 0, at: 0.0, ..last.clone() } == WatchState { position_ms: 0, at: 0.0, ..next.clone() };
                if !same {
                    true
                } else if next.playing {
                    self.start_ms.is_none_or(|s| s.abs_diff(start) > SEEK_SLACK_MS)
                } else {
                    last.position_ms.abs_diff(next.position_ms) > SEEK_SLACK_MS
                }
            }
        };
        if changed {
            self.start_ms = next.playing.then_some(start);
            self.last = Some(next.clone());
        }
        changed
    }

    /// The last state sent, for a watch that asks.
    pub fn last(&self) -> Option<&WatchState> {
        self.last.as_ref()
    }

    /// Forget what was sent: a new watch, or the watch app installed again.
    pub fn reset(&mut self) {
        self.last = None;
        self.start_ms = None;
    }
}

/// A row on the watch: a song in Up next, or something in Library.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    pub title: String,
    pub subtitle: Option<String>,
    /// What to send back to play it.
    pub key: String,
    /// It can be kept on the watch (an album, playlist, mix or Liked songs).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub keep: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Section {
    pub title: Option<String>,
    pub rows: Vec<Row>,
}

/// Up next: the songs queued by hand, then the rest (CarPlay's list).
pub fn queue_rows(q: &QueueView) -> Vec<Row> {
    carplay::up_next(q)
        .into_iter()
        .take(QUEUE_MAX)
        .filter_map(|i| match i.action {
            CarAction::Jump(id) => Some(Row { title: i.title, subtitle: i.subtitle, key: id, keep: false }),
            _ => None,
        })
        .collect()
}

/// Library as sent, and what each of its keys plays.
#[derive(Debug, Clone, Default)]
pub struct Library {
    /// Keys start with this, so a key from an older Library is refused.
    pub rev: u32,
    pub sections: Vec<Section>,
    pub actions: Vec<CarAction>,
    /// Each action's row title, for an item kept on the watch.
    pub titles: Vec<String>,
}

impl Library {
    /// What a key plays.
    pub fn action(&self, key: &str) -> Result<&CarAction, &'static str> {
        let (rev, i) = key.split_once('.').ok_or(OLD_KEY)?;
        if rev.parse::<u32>().ok() != Some(self.rev) {
            return Err(OLD_KEY);
        }
        i.parse::<usize>().ok().and_then(|i| self.actions.get(i)).ok_or(OLD_KEY)
    }

    /// The item a key keeps on the watch, with its title.
    pub fn keep(&self, key: &str) -> Result<super::apple_watch_keep::Kept, &'static str> {
        let action = self.action(key)?;
        let i = self.actions.iter().position(|a| std::ptr::eq(a, action)).unwrap_or(0);
        let (kind, id) = super::apple_watch_keep::keepable(action).ok_or(CANT_KEEP)?;
        Ok(super::apple_watch_keep::Kept { kind, id, title: self.titles.get(i).cloned().unwrap_or_default() })
    }

    fn add(&mut self, item: CarItem) -> Option<Row> {
        let action = playable(item.action)?;
        let key = format!("{}.{}", self.rev, self.actions.len());
        let keep = super::apple_watch_keep::keepable(&action).is_some();
        self.actions.push(action);
        self.titles.push(item.title.clone());
        Some(Row { title: item.title, subtitle: item.subtitle, key, keep })
    }

    fn section(&mut self, title: Option<&str>, items: impl IntoIterator<Item = CarItem>, max: usize) {
        let rows: Vec<Row> = items.into_iter().filter_map(|i| self.add(i)).take(max).collect();
        if !rows.is_empty() {
            self.sections.push(Section { title: title.map(str::to_string), rows });
        }
    }
}

/// A car row as something the watch can play in one tap: an opened list
/// plays from the top; rows that only open more lists are left out.
fn playable(action: CarAction) -> Option<CarAction> {
    match action {
        CarAction::Open(CarList::Songs { kind, id, .. }) => Some(CarAction::Play(PlayContext { kind, id: Some(id), track_ids: None })),
        a @ (CarAction::Play(_) | CarAction::Shuffle(_) | CarAction::ShuffleLibrary | CarAction::Start { .. }) => Some(a),
        _ => None,
    }
}

/// The watch's Library: CarPlay's Home rows (Shuffle my library, Liked
/// songs, Jump back in, Made for you) and then Playlists in the phone
/// Library's order.
pub fn library(c: &Connection, rev: u32, liked_min: f64) -> AppResult<Library> {
    let mut lib = Library { rev, ..Default::default() };
    let mut mixes = Vec::new();
    for s in carplay::home_sections(c, carplay::LIST_MAX)? {
        // CarPlay's "More" rows only open other lists.
        if s.header.as_deref() == Some("More") {
            continue;
        }
        if s.header.as_deref() == Some("Made for you") {
            mixes.extend(s.rows.into_iter().filter_map(|r| match r {
                CarRow::Item(i) => Some(i),
                CarRow::Covers { .. } => None,
            }));
            continue;
        }
        let mut plain = Vec::new();
        for row in s.rows {
            match row {
                CarRow::Item(i) => plain.push(i),
                CarRow::Covers { title, items } => {
                    lib.section(None, std::mem::take(&mut plain), usize::MAX);
                    lib.section(Some(&title), items, carplay::COVERS_MAX);
                }
            }
        }
        lib.section(s.header.as_deref(), plain, usize::MAX);
    }
    let view = View { liked_min, room: carplay::LIST_MAX, offline: None };
    let playlists = carplay::page(c, &CarList::Playlists, &view, 0)?;
    lib.section(Some("Playlists"), playlists, PLAYLISTS_MAX);
    lib.section(Some("Made for you"), mixes, carplay::MIXES_MAX);
    Ok(lib)
}

/// The Library answer.
pub fn library_json(lib: &Library) -> String {
    serde_json::json!({ "sections": lib.sections }).to_string()
}

/// The Up next answer.
pub fn queue_json(rows: &[Row]) -> String {
    serde_json::json!({ "rows": rows }).to_string()
}

/// A cover small enough for the watch: a JPEG at most [`COVER_SIDE`]
/// square, cropped to its middle.
pub fn watch_cover(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let img = super::art::decode_limited(bytes)?;
    let (w, h) = (img.width(), img.height());
    let img = match carplay::square_crop(w as usize, h as usize) {
        Some((x, y, side)) => img.crop_imm(x as u32, y as u32, side as u32, side as u32),
        None => img,
    };
    let img = if img.width() > COVER_SIDE { img.thumbnail(COVER_SIDE, COVER_SIDE) } else { img };
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 78)
        .encode_image(&img.to_rgb8())
        .map_err(|e| e.to_string())?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::source::ContextKind;

    fn brief(status: PlayerStatus, title: &str, pos: u64) -> Brief {
        Brief {
            status: Some(status),
            track: Some(BriefTrack {
                id: "t1".into(),
                title: title.into(),
                album_title: "Album".into(),
                artist_title: "Album artist".into(),
                track_artist: Some("Singer".into()),
                thumb: Some("/library/metadata/1/thumb/2".into()),
                duration_ms: 200_000,
            }),
            position_ms: pos,
            duration_ms: 200_000,
        }
    }

    #[test]
    fn requests_read_from_json() {
        assert_eq!(Request::parse(r#"{"op":"toggle"}"#), Ok(Request::Toggle));
        assert_eq!(Request::parse(r#"{"op":"jump","id":"q7"}"#), Ok(Request::Jump { id: "q7".into() }));
        assert_eq!(Request::parse(r#"{"op":"play","key":"3.1"}"#), Ok(Request::Play { key: "3.1".into() }));
        assert_eq!(Request::Toggle.button(), Some(1));
        assert_eq!(Request::Next.button(), Some(2));
        assert_eq!(Request::Previous.button(), Some(3));
        assert_eq!(Request::Like.button(), None);
        assert_eq!(Request::parse(r#"{"op":"keep","key":"3.1"}"#), Ok(Request::Keep { key: "3.1".into() }));
        assert_eq!(
            Request::parse(r#"{"op":"unkeep","kind":"playlist","id":"9"}"#),
            Ok(Request::Unkeep { kind: ItemKind::Playlist, id: "9".into() })
        );
        assert_eq!(Request::parse(r#"{"op":"have"}"#), Ok(Request::Have { ids: Vec::new(), rev: 0 }));
        assert_eq!(
            Request::parse(r#"{"op":"played","plays":[{"id":"5","startedAt":1000,"listenedMs":200000,"completed":true}]}"#),
            Ok(Request::Played { plays: vec![WatchPlay { id: "5".into(), started_at: 1000, listened_ms: 200_000, completed: true }] })
        );
        assert_eq!(Request::parse(r#"{"op":"setLike","id":"5","liked":true}"#), Ok(Request::SetLike { id: "5".into(), liked: true }));
    }

    #[test]
    fn only_keepable_rows_offer_keep_and_their_key_gives_the_item() {
        let album = CarAction::Play(PlayContext { kind: ContextKind::Album, id: Some("a1".into()), track_ids: None });
        let lib = Library {
            rev: 2,
            sections: Vec::new(),
            actions: vec![CarAction::ShuffleLibrary, album],
            titles: vec!["Shuffle my library".into(), "Slow Harbour".into()],
        };
        assert_eq!(lib.keep("2.0"), Err(CANT_KEEP));
        let k = lib.keep("2.1").unwrap();
        assert_eq!((k.kind, k.id.as_str(), k.title.as_str()), (ItemKind::Album, "a1", "Slow Harbour"));
        assert_eq!(lib.keep("1.1"), Err(OLD_KEY));
    }

    #[test]
    fn bad_requests_get_an_error() {
        for bad in ["", "not json", r#"{"op":"selfDestruct"}"#, r#"{"op":"jump"}"#, r#"{"nope":1}"#] {
            assert!(Request::parse(bad).is_err(), "{bad} was taken");
        }
        let e: serde_json::Value = serde_json::from_str(&error("nope")).unwrap();
        assert_eq!(e["error"], "nope");
    }

    #[test]
    fn requests_before_setup_say_starting() {
        let e: serde_json::Value = serde_json::from_str(&error(STARTING)).unwrap();
        assert_eq!(e["error"], STARTING, "the watch asks again on exactly this word");
    }

    #[test]
    fn state_carries_the_song_and_its_own_artist() {
        let s = state_of(&brief(PlayerStatus::Playing, "Song", 1_000), &Extra { liked: true, explicit: true, ..Default::default() }, 10_000);
        assert!(s.has_song && s.playing && s.liked && s.explicit && !s.hidden);
        assert_eq!((s.title.as_str(), s.artist.as_str(), s.album.as_str()), ("Song", "Singer", "Album"));
        assert_eq!((s.position_ms, s.duration_ms, s.at), (1_000, 200_000, 10.0));
        assert_eq!(s.cover_key.as_deref(), Some("/library/metadata/1/thumb/2"));
        let json: serde_json::Value = serde_json::to_value(&s).unwrap();
        for key in ["hasSong", "positionMs", "durationMs", "coverKey", "signedOut"] {
            assert!(json.get(key).is_some(), "{key} missing for the Swift side");
        }
    }

    #[test]
    fn nothing_queued_is_no_song() {
        let s = state_of(&Brief::default(), &Extra { signed_out: true, ..Default::default() }, 5_000);
        assert!(!s.has_song && !s.playing && s.signed_out);
        assert!(s.title.is_empty() && s.cover_key.is_none());
    }

    #[test]
    fn a_hidden_song_stays_on_the_phone() {
        let s = state_of(&brief(PlayerStatus::Paused, "Secret", 5_000), &Extra { hidden: true, explicit: true, ..Default::default() }, 1_000);
        assert!(s.has_song && s.hidden && !s.playing);
        assert!(s.title.is_empty() && s.artist.is_empty() && s.album.is_empty());
        assert!(s.cover_key.is_none() && !s.explicit && s.position_ms == 0);
    }

    #[test]
    fn steady_playback_pushes_nothing() {
        let mut p = Pusher::default();
        assert!(p.should_push(&state_of(&brief(PlayerStatus::Playing, "Song", 0), &Extra::default(), 100_000)));
        // A minute on, a minute in: the same song in the same place.
        for i in 1..=60u64 {
            let s = state_of(&brief(PlayerStatus::Playing, "Song", i * 1_000), &Extra::default(), 100_000 + i * 1_000);
            assert!(!p.should_push(&s), "pushed at {i} s");
        }
    }

    #[test]
    fn a_seek_pushes() {
        let mut p = Pusher::default();
        assert!(p.should_push(&state_of(&brief(PlayerStatus::Playing, "Song", 0), &Extra::default(), 100_000)));
        assert!(p.should_push(&state_of(&brief(PlayerStatus::Playing, "Song", 90_000), &Extra::default(), 101_000)));
        // Paused, then moved while paused.
        assert!(p.should_push(&state_of(&brief(PlayerStatus::Paused, "Song", 90_000), &Extra::default(), 102_000)));
        assert!(!p.should_push(&state_of(&brief(PlayerStatus::Paused, "Song", 90_000), &Extra::default(), 150_000)));
        assert!(p.should_push(&state_of(&brief(PlayerStatus::Paused, "Song", 10_000), &Extra::default(), 151_000)));
    }

    #[test]
    fn a_like_a_pause_and_a_new_song_push() {
        let mut p = Pusher::default();
        let at = 100_000;
        assert!(p.should_push(&state_of(&brief(PlayerStatus::Playing, "Song", 0), &Extra::default(), at)));
        assert!(p.should_push(&state_of(&brief(PlayerStatus::Playing, "Song", 0), &Extra { liked: true, ..Default::default() }, at)));
        assert!(p.should_push(&state_of(&brief(PlayerStatus::Paused, "Song", 0), &Extra { liked: true, ..Default::default() }, at)));
        assert!(p.should_push(&state_of(&brief(PlayerStatus::Paused, "Other", 0), &Extra::default(), at)));
        p.reset();
        assert!(p.should_push(&state_of(&brief(PlayerStatus::Paused, "Other", 0), &Extra::default(), at)), "a new watch is told");
    }

    #[test]
    fn an_old_library_key_is_refused() {
        let lib = Library {
            rev: 4,
            sections: Vec::new(),
            actions: vec![CarAction::ShuffleLibrary],
            titles: vec!["Shuffle my library".into()],
        };
        assert_eq!(lib.action("4.0"), Ok(&CarAction::ShuffleLibrary));
        for old in ["3.0", "4.1", "4", "x.0", "", "4.-1"] {
            assert_eq!(lib.action(old), Err(OLD_KEY), "{old}");
        }
    }

    #[test]
    fn opened_lists_play_from_the_top_and_other_rows_stay_off() {
        let songs = CarAction::Open(CarList::Songs { kind: ContextKind::Playlist, id: "p1".into(), title: "Road".into() });
        assert_eq!(
            playable(songs),
            Some(CarAction::Play(PlayContext { kind: ContextKind::Playlist, id: Some("p1".into()), track_ids: None }))
        );
        assert_eq!(playable(CarAction::ShuffleLibrary), Some(CarAction::ShuffleLibrary));
        assert_eq!(playable(CarAction::Open(CarList::Albums)), None);
        assert_eq!(playable(CarAction::Search), None);
        assert_eq!(playable(CarAction::Info), None);
    }

    #[test]
    fn a_damaged_cover_is_left_out() {
        assert!(watch_cover(b"not a picture").is_err());
        assert!(watch_cover(&[]).is_err());
    }

    #[test]
    fn covers_come_out_small_and_square() {
        let img = image::RgbImage::from_pixel(900, 600, image::Rgb([200, 100, 50]));
        let mut png = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let out = watch_cover(&png).unwrap();
        let back = image::load_from_memory(&out).unwrap();
        assert_eq!((back.width(), back.height()), (COVER_SIDE, COVER_SIDE));
        assert!(out.len() < 30_000, "{} bytes is too much for a watch message", out.len());
    }

    async fn synced(artists: usize, albums_per: usize) -> (crate::db::DbHandle, tempfile::TempDir) {
        use crate::db::fake::{self, FakeSource};
        use crate::db::source::LibrarySource;
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::DbHandle::open(dir.path().join("library.db")).unwrap();
        let src = std::sync::Arc::new(FakeSource::new(fake::generated(artists, albums_per, 3)));
        db.sync_once(src as std::sync::Arc<dyn LibrarySource>, true).await.unwrap();
        (db, dir)
    }

    #[tokio::test]
    async fn library_plays_in_one_tap_and_every_key_works() {
        let (db, _dir) = synced(4, 3).await;
        db.write(|c| {
            c.execute_batch("UPDATE albums SET last_viewed_at = 1000 + rowid, view_count = 1")?;
            Ok(())
        })
        .unwrap();
        let lib = db.read(|c| library(c, 7, 10.0)).unwrap();
        let titles: Vec<_> = lib.sections.iter().map(|s| s.title.as_deref()).collect();
        assert_eq!(titles[0], None, "Shuffle and Liked songs first, untitled");
        assert_eq!(lib.sections[0].rows[0].title, "Shuffle my library");
        assert_eq!(lib.sections[0].rows[1].title, "Liked songs");
        assert!(titles.contains(&Some("Jump back in")));
        assert!(!titles.contains(&Some("More")), "rows that only open lists stay off the watch");
        for row in lib.sections.iter().flat_map(|s| &s.rows) {
            let a = lib.action(&row.key).unwrap_or_else(|e| panic!("{} has a dead key: {e}", row.title));
            assert!(matches!(a, CarAction::Play(_) | CarAction::ShuffleLibrary), "{} doesn't play in one tap: {a:?}", row.title);
        }
        let liked = lib.action(&lib.sections[0].rows[1].key).unwrap();
        assert!(matches!(liked, CarAction::Play(PlayContext { kind: ContextKind::Liked, .. })));
        let json: serde_json::Value = serde_json::from_str(&library_json(&lib)).unwrap();
        assert!(json["sections"][0]["rows"][0]["key"].as_str().is_some_and(|k| k.starts_with("7.")));
        assert!(json["sections"][0]["rows"][0].get("keep").is_none(), "Shuffle my library can't be kept");
        assert_eq!(json["sections"][0]["rows"][1]["keep"], true, "Liked songs can");
        assert_eq!(lib.keep(&lib.sections[0].rows[1].key).map(|k| k.kind), Ok(ItemKind::Liked));
    }

    #[tokio::test]
    async fn an_empty_library_still_offers_liked_songs() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::DbHandle::open(dir.path().join("library.db")).unwrap();
        let lib = db.read(|c| library(c, 1, 10.0)).unwrap();
        let rows: Vec<_> = lib.sections.iter().flat_map(|s| &s.rows).map(|r| r.title.as_str()).collect();
        assert_eq!(rows, ["Liked songs"]);
    }
}
