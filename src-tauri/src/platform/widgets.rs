//! The iPhone's Home Screen and Lock Screen widgets and the Control Center
//! buttons.
//!
//! The app and its widgets share one folder (an App Group). The app writes
//! what's playing there as `now.json` plus a small cover, and asks iOS to
//! redraw the widgets. The widgets' buttons come back into the app as
//! [`OsCommand`]s through [`Remote`]. Everything here is plain Rust so the
//! tests run on any computer; `ios_widgets.rs` holds the iPhone glue.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use serde::Serialize;

use super::media::{NowPlaying, OsCommand, Playback};

/// The folder the app shares with its widgets. The Swift side uses the same name.
pub const APP_GROUP: &str = "group.com.silvercyclops999.platter";
/// What the widgets read.
pub const SNAPSHOT_FILE: &str = "now.json";
/// Covers are shrunk to this many pixels on their longest side. Widgets
/// refuse pictures much bigger than the space they're drawn in.
pub const COVER_SIDE: u32 = 360;
const COVER_PREFIX: &str = "widget-cover-";
/// A playing song whose start moved by more than this was seeked.
const SEEK_SLACK_MS: u64 = 3_000;
/// Fast skipping redraws the widgets at most this often.
const MIN_GAP: Duration = Duration::from_millis(1_000);

/// What the widgets show. Field names are the Swift side's.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Snapshot {
    /// Bumped if the layout of this file changes.
    pub version: u32,
    /// There is a song to show (playing now, or the last one played).
    pub has_song: bool,
    /// The song is kept off the widgets by the setting: they show controls only.
    pub hidden: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub explicit: bool,
    pub playing: bool,
    /// Where the song was at `at`.
    pub position_ms: u64,
    pub duration_ms: u64,
    /// Seconds since 1970 when `position_ms` was true. A playing widget
    /// works out the rest itself.
    pub at: f64,
    /// A file in the shared folder.
    pub cover: Option<String>,
}

/// The parts of a snapshot that, when they change, need a redraw.
#[derive(Debug, Clone, PartialEq)]
struct Shown {
    now: NowPlaying,
    playing: bool,
    hidden: bool,
}

/// Keeps the shared folder in step with the player, writing only when
/// something the widgets show changed.
pub struct Feed {
    dir: PathBuf,
    reload: Box<dyn Fn() + Send>,
    shown: Option<Shown>,
    /// The playing song's start time (`at - position`) in ms since 1970, to spot seeks.
    start_ms: Option<u64>,
    /// Where a paused song stands, to spot seeks while paused.
    paused_at: Option<u64>,
    /// The cover source and the file made from it.
    cover: Option<(PathBuf, Option<String>)>,
    last_write: Option<Instant>,
    /// A change that came too soon after the last write, waiting for [`Feed::tick`].
    pending: Option<Snapshot>,
}

impl Feed {
    pub fn new(dir: PathBuf, reload: Box<dyn Fn() + Send>) -> Self {
        Self { dir, reload, shown: None, start_ms: None, paused_at: None, cover: None, last_write: None, pending: None }
    }

    /// The widgets' folder on this device, when the app has one.
    pub fn on_this_device() -> Option<Self> {
        #[cfg(target_os = "ios")]
        {
            let dir = super::ios_widgets::shared_dir()?;
            Some(Self::new(dir, Box::new(super::ios_widgets::reload)))
        }
        #[cfg(not(target_os = "ios"))]
        None
    }

    /// The player's latest state. `now` is None when nothing is queued:
    /// the widgets then keep the last song, paused.
    pub fn update(&mut self, now: Option<&NowPlaying>, playback: Playback, show_song: bool, wall: SystemTime, at: Instant) {
        let Some(snap) = self.next(now, playback, show_song, wall) else { return };
        if self.last_write.is_some_and(|t| at.saturating_duration_since(t) < MIN_GAP) {
            self.pending = Some(snap);
            return;
        }
        self.write(snap, at);
    }

    /// Writes a change held back by [`Feed::update`] once enough time has passed.
    pub fn tick(&mut self, at: Instant) {
        if self.last_write.is_some_and(|t| at.saturating_duration_since(t) < MIN_GAP) {
            return;
        }
        if let Some(snap) = self.pending.take() {
            self.write(snap, at);
        }
    }

    /// The snapshot to write, if the widgets would look different.
    fn next(&mut self, now: Option<&NowPlaying>, playback: Playback, show_song: bool, wall: SystemTime) -> Option<Snapshot> {
        let wall_ms = wall.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
        let (playing, position) = match playback {
            Playback::Playing(p) => (true, p),
            Playback::Paused(p) => (false, p),
            Playback::Stopped => (false, 0),
        };
        // Nothing queued: keep showing the last song, paused.
        // Nothing played since the app opened: leave the folder as the last
        // run left it.
        let now = match now {
            Some(n) => n.clone(),
            None => self.shown.as_ref()?.now.clone(),
        };
        let has_song = !now.title.is_empty();
        let playing = playing && has_song;
        let shown = Shown { now, playing, hidden: !show_song };
        let start = wall_ms.saturating_sub(position);
        let mut changed = self.shown.as_ref() != Some(&shown);
        if !changed && playing {
            changed = self.start_ms.is_some_and(|s| s.abs_diff(start) > SEEK_SLACK_MS);
        }
        if !changed && !playing && matches!(playback, Playback::Paused(_)) {
            changed = self.paused_at.is_some_and(|p| p.abs_diff(position) > SEEK_SLACK_MS);
        }
        if !changed {
            return None;
        }
        // Compared with what the widgets were last told, so a slow drift
        // (a long stall) still counts once it adds up.
        self.start_ms = playing.then_some(start);
        self.paused_at = (!playing).then_some(position);
        let cover = if shown.hidden { None } else { self.cover_for(shown.now.cover.as_deref()) };
        let n = &shown.now;
        let snap = if shown.hidden {
            Snapshot {
                version: 1,
                has_song,
                hidden: true,
                title: String::new(),
                artist: String::new(),
                album: String::new(),
                explicit: false,
                playing,
                position_ms: 0,
                duration_ms: 0,
                at: wall_ms as f64 / 1000.0,
                cover: None,
            }
        } else {
            Snapshot {
                version: 1,
                has_song,
                hidden: false,
                title: n.title.clone(),
                artist: n.artist.clone(),
                album: n.album.clone(),
                explicit: n.explicit,
                playing,
                position_ms: position,
                duration_ms: n.duration_ms,
                at: wall_ms as f64 / 1000.0,
                cover,
            }
        };
        self.shown = Some(shown);
        Some(snap)
    }

    /// The shared-folder copy of a cover, made once per cover.
    fn cover_for(&mut self, src: Option<&Path>) -> Option<String> {
        let src = src?;
        // The file may have been cleared since (a song shown without its
        // cover yet, or the song hidden), so only a file still there counts.
        if let Some((have, name)) = &self.cover
            && have == src
            && name.as_ref().is_none_or(|n| self.dir.join(n).exists())
        {
            return name.clone();
        }
        let name = match shrink_cover(src, &self.dir) {
            Ok(name) => Some(name),
            Err(e) => {
                tracing::debug!("widgets: no cover: {e}");
                None
            }
        };
        self.cover = Some((src.to_path_buf(), name.clone()));
        name
    }

    fn write(&mut self, snap: Snapshot, at: Instant) {
        self.pending = None;
        self.last_write = Some(at);
        if let Err(e) = write_snapshot(&self.dir, &snap) {
            tracing::debug!("widgets: couldn't save what's playing: {e}");
            return;
        }
        remove_old_covers(&self.dir, snap.cover.as_deref());
        (self.reload)();
    }
}

/// Writes the snapshot whole: to a temporary file first, then moved into
/// place, so a widget never reads half a file.
pub fn write_snapshot(dir: &Path, snap: &Snapshot) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let body = serde_json::to_vec(snap).map_err(std::io::Error::other)?;
    let tmp = dir.join(format!("{SNAPSHOT_FILE}.tmp"));
    std::fs::write(&tmp, body)?;
    std::fs::rename(tmp, dir.join(SNAPSHOT_FILE))
}

/// A small JPEG of the cover in the shared folder; returns its file name.
/// The name follows the source, so a widget never shows a stale picture
/// under a reused name.
pub fn shrink_cover(src: &Path, dir: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(src).map_err(|e| e.to_string())?;
    let hash = Sha256::digest(&bytes);
    let name = format!("{COVER_PREFIX}{}.jpg", hash.iter().take(8).map(|b| format!("{b:02x}")).collect::<String>());
    let path = dir.join(&name);
    if path.exists() {
        return Ok(name);
    }
    let img = super::art::decode_limited(&bytes)?;
    let img = if img.width().max(img.height()) > COVER_SIDE { img.thumbnail(COVER_SIDE, COVER_SIDE) } else { img };
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85).encode_image(&img.to_rgb8()).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!("{name}.tmp"));
    std::fs::write(&tmp, out).map_err(|e| e.to_string())?;
    std::fs::rename(tmp, &path).map_err(|e| e.to_string())?;
    Ok(name)
}

/// Covers other than `keep` go, so the folder holds one picture.
fn remove_old_covers(dir: &Path, keep: Option<&str>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with(COVER_PREFIX) && Some(name) != keep {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// A widget or Control Center button. The numbers are the Swift side's.
pub fn command_for(code: u8) -> Option<OsCommand> {
    Some(match code {
        1 => OsCommand::Toggle,
        2 => OsCommand::Next,
        3 => OsCommand::Previous,
        4 => OsCommand::Play,
        5 => OsCommand::Pause,
        _ => return None,
    })
}

type Sink = std::sync::Arc<dyn Fn(OsCommand) + Send + Sync>;

/// Where the widgets' buttons go. A button pressed while Platter is still
/// starting (iOS opens it in the background for the press) waits here
/// until the player is ready.
#[derive(Default)]
pub struct Remote {
    sink: Option<Sink>,
    waiting: Vec<OsCommand>,
}

/// Presses kept while the player starts; more than this is someone
/// tapping away at a frozen widget, and only the last few matter.
const MAX_WAITING: usize = 4;

impl Remote {
    /// The player is ready: run what was pressed while it started.
    pub fn connect(&mut self, sink: Sink) {
        for c in self.waiting.drain(..) {
            sink(c);
        }
        self.sink = Some(sink);
    }

    /// A button press from a widget. False for a code this app doesn't know.
    pub fn press(&mut self, code: u8) -> bool {
        let Some(c) = command_for(code) else { return false };
        match &self.sink {
            Some(sink) => sink(c),
            None => {
                if self.waiting.len() == MAX_WAITING {
                    self.waiting.remove(0);
                }
                self.waiting.push(c);
            }
        }
        true
    }
}

/// The app's one [`Remote`].
pub static REMOTE: Mutex<Remote> = Mutex::new(Remote { sink: None, waiting: Vec::new() });

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn song(title: &str) -> NowPlaying {
        NowPlaying { title: title.into(), artist: "Artist".into(), album: "Album".into(), duration_ms: 200_000, cover: None, explicit: false }
    }

    fn feed(dir: &Path) -> (Feed, Arc<AtomicUsize>) {
        let n = Arc::new(AtomicUsize::new(0));
        let c = n.clone();
        (Feed::new(dir.to_path_buf(), Box::new(move || { c.fetch_add(1, Ordering::Relaxed); })), n)
    }

    fn read(dir: &Path) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(dir.join(SNAPSHOT_FILE)).unwrap()).unwrap()
    }

    fn secs(s: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_800_000_000 + s)
    }

    #[test]
    fn writes_the_song_and_redraws_once_per_change() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut f, reloads) = feed(tmp.path());
        let t0 = Instant::now();
        let a = song("One");
        f.update(Some(&a), Playback::Playing(0), true, secs(0), t0);
        let v = read(tmp.path());
        assert_eq!(v["title"], "One");
        assert_eq!(v["artist"], "Artist");
        assert_eq!(v["playing"], true);
        assert_eq!(v["has_song"], true);
        assert_eq!(v["hidden"], false);
        assert_eq!(v["version"], 1);
        assert_eq!(reloads.load(Ordering::Relaxed), 1);
        // Playing on: positions every few seconds change nothing the widgets show.
        for s in 1..20 {
            f.update(Some(&a), Playback::Playing(s * 1000), true, secs(s), t0 + Duration::from_secs(s));
        }
        assert_eq!(reloads.load(Ordering::Relaxed), 1, "steady playback never redraws");
        // Pause: one redraw.
        f.update(Some(&a), Playback::Paused(20_000), true, secs(20), t0 + Duration::from_secs(20));
        assert_eq!(read(tmp.path())["playing"], false);
        assert_eq!(read(tmp.path())["position_ms"], 20_000);
        assert_eq!(reloads.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn a_seek_redraws_so_the_progress_line_is_right() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut f, reloads) = feed(tmp.path());
        let t0 = Instant::now();
        let a = song("One");
        f.update(Some(&a), Playback::Playing(0), true, secs(0), t0);
        f.update(Some(&a), Playback::Playing(90_000), true, secs(5), t0 + Duration::from_secs(5));
        assert_eq!(reloads.load(Ordering::Relaxed), 2);
        assert_eq!(read(tmp.path())["position_ms"], 90_000);
        // Paused, then dragged.
        f.update(Some(&a), Playback::Paused(95_000), true, secs(10), t0 + Duration::from_secs(10));
        f.update(Some(&a), Playback::Paused(30_000), true, secs(12), t0 + Duration::from_secs(12));
        assert_eq!(reloads.load(Ordering::Relaxed), 4);
        assert_eq!(read(tmp.path())["position_ms"], 30_000);
    }

    #[test]
    fn nothing_queued_keeps_the_last_song_paused() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut f, _) = feed(tmp.path());
        let t0 = Instant::now();
        f.update(Some(&song("Last")), Playback::Playing(1_000), true, secs(0), t0);
        f.update(None, Playback::Stopped, true, secs(5), t0 + Duration::from_secs(5));
        let v = read(tmp.path());
        assert_eq!(v["title"], "Last", "the last thing played stays on the widget");
        assert_eq!(v["playing"], false);
        assert_eq!(v["has_song"], true);
    }

    #[test]
    fn a_fresh_start_with_nothing_queued_leaves_the_last_run_alone() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(SNAPSHOT_FILE), br#"{"title":"From last time"}"#).unwrap();
        let (mut f, reloads) = feed(tmp.path());
        f.update(None, Playback::Stopped, true, secs(0), Instant::now());
        assert_eq!(read(tmp.path())["title"], "From last time");
        assert_eq!(reloads.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn the_setting_keeps_the_song_off_the_widgets() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut f, reloads) = feed(tmp.path());
        let t0 = Instant::now();
        let a = song("Private");
        f.update(Some(&a), Playback::Playing(0), false, secs(0), t0);
        let v = read(tmp.path());
        assert_eq!(v["hidden"], true);
        assert_eq!(v["title"], "");
        assert_eq!(v["artist"], "");
        assert_eq!(v["cover"], serde_json::Value::Null);
        assert_eq!(v["playing"], true, "the buttons still know play from pause");
        // Turning it back on redraws with the song.
        f.update(Some(&a), Playback::Playing(2_000), true, secs(2), t0 + Duration::from_secs(2));
        assert_eq!(read(tmp.path())["title"], "Private");
        assert_eq!(reloads.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn fast_skipping_redraws_at_most_once_a_second_and_the_last_song_wins() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut f, reloads) = feed(tmp.path());
        let t0 = Instant::now();
        f.update(Some(&song("1")), Playback::Playing(0), true, secs(0), t0);
        for (i, name) in ["2", "3", "4"].iter().enumerate() {
            let ms = 100 * (i as u64 + 1);
            f.update(Some(&song(name)), Playback::Playing(0), true, secs(0), t0 + Duration::from_millis(ms));
        }
        assert_eq!(reloads.load(Ordering::Relaxed), 1);
        assert_eq!(read(tmp.path())["title"], "1");
        f.tick(t0 + Duration::from_millis(500));
        assert_eq!(reloads.load(Ordering::Relaxed), 1, "still too soon");
        f.tick(t0 + Duration::from_millis(1_100));
        assert_eq!(reloads.load(Ordering::Relaxed), 2);
        assert_eq!(read(tmp.path())["title"], "4");
        f.tick(t0 + Duration::from_secs(5));
        assert_eq!(reloads.load(Ordering::Relaxed), 2, "nothing left to write");
    }

    #[test]
    fn covers_are_shrunk_into_the_shared_folder_and_old_ones_go() {
        let tmp = tempfile::tempdir().unwrap();
        let art = tempfile::tempdir().unwrap();
        let big = art.path().join("big.png");
        image::RgbImage::from_pixel(1200, 1000, image::Rgb([200, 30, 30])).save(&big).unwrap();
        let other = art.path().join("other.png");
        image::RgbImage::from_pixel(100, 100, image::Rgb([30, 200, 30])).save(&other).unwrap();
        let (mut f, _) = feed(tmp.path());
        let t0 = Instant::now();
        let mut a = song("One");
        a.cover = Some(big.clone());
        f.update(Some(&a), Playback::Playing(0), true, secs(0), t0);
        let name = read(tmp.path())["cover"].as_str().unwrap().to_owned();
        let pic = image::open(tmp.path().join(&name)).unwrap();
        assert!(pic.width() <= COVER_SIDE && pic.height() <= COVER_SIDE, "{}x{}", pic.width(), pic.height());
        assert_eq!(pic.width(), COVER_SIDE, "the long side fills the size");
        let mut b = song("Two");
        b.cover = Some(other);
        f.update(Some(&b), Playback::Playing(0), true, secs(5), t0 + Duration::from_secs(5));
        let second = read(tmp.path())["cover"].as_str().unwrap().to_owned();
        assert_ne!(name, second);
        assert!(!tmp.path().join(&name).exists(), "the old cover is removed");
        assert!(tmp.path().join(&second).exists());
        let covers = std::fs::read_dir(tmp.path()).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with(COVER_PREFIX)).count();
        assert_eq!(covers, 1);
    }

    #[test]
    fn the_same_cover_comes_back_after_a_song_shown_without_one() {
        let tmp = tempfile::tempdir().unwrap();
        let art = tempfile::tempdir().unwrap();
        let pic = art.path().join("album.png");
        image::RgbImage::from_pixel(100, 100, image::Rgb([30, 30, 200])).save(&pic).unwrap();
        let (mut f, _) = feed(tmp.path());
        let t0 = Instant::now();
        let mut a = song("One");
        a.cover = Some(pic.clone());
        f.update(Some(&a), Playback::Playing(0), true, secs(0), t0);
        // The next song on the album: first without its cover, then with the same one.
        let mut b = song("Two");
        f.update(Some(&b), Playback::Playing(0), true, secs(5), t0 + Duration::from_secs(5));
        b.cover = Some(pic.clone());
        f.update(Some(&b), Playback::Playing(500), true, secs(6), t0 + Duration::from_secs(7));
        let name = read(tmp.path())["cover"].as_str().unwrap().to_owned();
        assert!(tmp.path().join(&name).exists(), "the named cover is there");
        // Hidden and shown again.
        f.update(Some(&b), Playback::Playing(3_000), false, secs(9), t0 + Duration::from_secs(9));
        f.update(Some(&b), Playback::Playing(5_000), true, secs(11), t0 + Duration::from_secs(11));
        let name = read(tmp.path())["cover"].as_str().unwrap().to_owned();
        assert!(tmp.path().join(&name).exists());
    }

    #[test]
    fn a_long_stall_counts_once_it_adds_up() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut f, reloads) = feed(tmp.path());
        let t0 = Instant::now();
        let a = song("One");
        f.update(Some(&a), Playback::Playing(0), true, secs(0), t0);
        // Each update a second late, never more than 3 s at once.
        for s in 1..=5u64 {
            f.update(Some(&a), Playback::Playing(s * 1000), true, secs(s * 2), t0 + Duration::from_secs(s * 2));
        }
        assert_eq!(reloads.load(Ordering::Relaxed), 2, "redrawn once the drift passed 3 s");
    }

    #[test]
    fn a_damaged_cover_shows_the_song_without_one() {
        let tmp = tempfile::tempdir().unwrap();
        let art = tempfile::tempdir().unwrap();
        let bad = art.path().join("bad.jpg");
        std::fs::write(&bad, b"not a picture").unwrap();
        let (mut f, reloads) = feed(tmp.path());
        let mut a = song("One");
        a.cover = Some(bad);
        f.update(Some(&a), Playback::Playing(0), true, secs(0), Instant::now());
        assert_eq!(read(tmp.path())["title"], "One");
        assert_eq!(read(tmp.path())["cover"], serde_json::Value::Null);
        assert_eq!(reloads.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_folder_that_cant_be_written_skips_the_redraw() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("not-a-folder");
        std::fs::write(&file, b"x").unwrap();
        let (mut f, reloads) = feed(&file);
        f.update(Some(&song("One")), Playback::Playing(0), true, secs(0), Instant::now());
        assert_eq!(reloads.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn button_codes_match_the_widgets() {
        assert_eq!(command_for(1), Some(OsCommand::Toggle));
        assert_eq!(command_for(2), Some(OsCommand::Next));
        assert_eq!(command_for(3), Some(OsCommand::Previous));
        assert_eq!(command_for(4), Some(OsCommand::Play));
        assert_eq!(command_for(5), Some(OsCommand::Pause));
        assert_eq!(command_for(0), None);
        assert_eq!(command_for(99), None);
    }

    #[test]
    fn presses_before_the_player_is_ready_wait_for_it() {
        let got = Arc::new(Mutex::new(Vec::new()));
        let mut r = Remote::default();
        assert!(r.press(1));
        assert!(r.press(2));
        assert!(!r.press(42), "unknown codes are refused");
        assert!(got.lock().is_empty());
        let g = got.clone();
        r.connect(Arc::new(move |c| g.lock().push(c)));
        assert_eq!(*got.lock(), vec![OsCommand::Toggle, OsCommand::Next]);
        r.press(3);
        assert_eq!(got.lock().last(), Some(&OsCommand::Previous));
    }

    #[test]
    fn only_the_last_few_presses_wait() {
        let got = Arc::new(Mutex::new(Vec::new()));
        let mut r = Remote::default();
        for _ in 0..10 {
            r.press(2);
        }
        r.press(1);
        let g = got.clone();
        r.connect(Arc::new(move |c| g.lock().push(c)));
        assert_eq!(got.lock().len(), MAX_WAITING);
        assert_eq!(got.lock().last(), Some(&OsCommand::Toggle));
    }
}
