//! The playing song's words for the iPhone's Words widget and the card in
//! the car (a Live Activity, which CarPlay shows on its Home screen).
//!
//! Like the widgets' `now.json`, the app writes `words.json` into the folder
//! it shares with them: the song, whether it plays, where it was at a moment,
//! and its timed lines. The widget and the card work out the line being sung
//! from that by themselves (src-tauri/ios/Shared/WordsSnapshot.swift), so the
//! file only changes when the song, play or pause, the words, the setting or
//! the timing (a seek or a stall) change. Everything here is plain Rust so
//! the tests run on any computer.

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use super::media::{NowPlaying, Playback};
use crate::lyrics::Shown;
use crate::settings::CarWords;

/// What the widget and the card read.
pub const WORDS_FILE: &str = "words.json";
/// A song's lines are cut to this many; the file stays small.
pub const MAX_LINES: usize = 400;
/// And each line to this many characters.
pub const MAX_CHARS: usize = 200;
/// Words need tighter timing than a progress line: a song whose start moved
/// by more than this (a seek, a stall) is written again.
const SLACK_MS: u64 = 400;
/// Fast skipping writes at most this often.
const MIN_GAP: Duration = Duration::from_millis(1_000);
/// The playing song's words are looked up again this often, so a timing
/// nudge or words that were still being written show up.
pub const LOOK_AGAIN: Duration = Duration::from_secs(30);
/// A lookup that never answered is given up after this.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(20);

/// What the file holds for the song.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum WordsState {
    /// The words haven't come back yet.
    Looking,
    Timed,
    /// Words without times: nothing to follow along with.
    Untimed,
    None,
}

/// One timed line. An empty one is a gap between verses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WordsLine {
    pub ms: u32,
    pub text: String,
}

/// A song's words, as the lyrics service gave them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Words {
    Timed(Vec<WordsLine>),
    Untimed,
    None,
}

impl Words {
    /// What the lyrics view would show, as lines to follow.
    pub fn from_shown(shown: Option<&Shown>) -> Self {
        let Some(s) = shown.filter(|s| s.has_words()) else { return Self::None };
        let l = &s.lyrics;
        if l.synced && !l.timed.is_empty() {
            let mut lines: Vec<WordsLine> = l
                .timed
                .iter()
                .take(MAX_LINES)
                .map(|t| WordsLine { ms: t.start_ms, text: clip(t.text.trim()) })
                .collect();
            lines.sort_by_key(|w| w.ms);
            if lines.iter().any(|w| !w.text.is_empty()) {
                return Self::Timed(lines);
            }
        }
        if l.lines.iter().any(|t| !t.trim().is_empty()) || l.timed.iter().any(|t| !t.text.trim().is_empty()) {
            Self::Untimed
        } else {
            Self::None
        }
    }
}

fn clip(s: &str) -> String {
    match s.char_indices().nth(MAX_CHARS) {
        Some((i, _)) => format!("{}…", s[..i].trim_end()),
        None => s.to_owned(),
    }
}

/// The file. Field names are the Swift side's.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WordsFile {
    /// Bumped if the layout of this file changes.
    pub version: u32,
    /// When the card in the car may show (the setting).
    pub card: CarWords,
    pub has_song: bool,
    /// The song is kept off the widgets by "Song on widgets": no words either.
    pub hidden: bool,
    /// The song's id, so the card can tell a new song from a seek.
    pub song: String,
    pub title: String,
    pub artist: String,
    pub playing: bool,
    /// Where the song was at `at`.
    pub position_ms: u64,
    pub duration_ms: u64,
    /// Seconds since 1970 when `position_ms` was true.
    pub at: f64,
    pub state: WordsState,
    pub lines: Vec<WordsLine>,
}

/// What the player said last, and the wall-clock time it was true.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Clock {
    playback: Playback,
    wall_ms: u64,
}

/// The parts of the file that, when they change, need a write.
#[derive(Debug, Clone, PartialEq)]
struct Visible {
    card: CarWords,
    hidden: bool,
    song: String,
    title: String,
    artist: String,
    duration_ms: u64,
    playing: bool,
    state: WordsState,
    /// Which words were written, by [`WordsFeed::words_rev`].
    words_rev: u64,
}

/// Keeps `words.json` in step with the player and the playing song's words.
pub struct WordsFeed {
    dir: PathBuf,
    reload: Box<dyn Fn() + Send>,
    /// The song playing, from the last update.
    song: Option<(String, NowPlaying)>,
    clock: Option<Clock>,
    show_song: bool,
    card: CarWords,
    /// The words of one song (the playing one, or one just skipped past).
    words: Option<(String, Words)>,
    /// Counts changes of `words`.
    words_rev: u64,
    /// The song whose words were last asked for, and when; and whether
    /// that lookup is still out.
    asked: Option<(String, Instant)>,
    out: bool,
    /// The words changed somewhere: the next lookup is due at once, and
    /// what it finds replaces timed words even when it finds none.
    dirty: bool,
    /// The lookup out now was asked for by such a change.
    out_forced: bool,
    /// Answers in a row that found less than the timed words shown.
    empty_streak: u8,
    shown: Option<Visible>,
    /// The playing song's start (`at - position`), or where it is paused,
    /// as last written.
    start_ms: Option<u64>,
    paused_at: Option<u64>,
    last_write: Option<Instant>,
    pending: Option<WordsFile>,
}

impl WordsFeed {
    pub fn new(dir: PathBuf, reload: Box<dyn Fn() + Send>) -> Self {
        Self {
            dir,
            reload,
            song: None,
            clock: None,
            show_song: true,
            card: CarWords::Car,
            words: None,
            words_rev: 0,
            asked: None,
            out: false,
            dirty: false,
            out_forced: false,
            empty_streak: 0,
            shown: None,
            start_ms: None,
            paused_at: None,
            last_write: None,
            pending: None,
        }
    }

    /// The shared folder on this device, when the app has one.
    pub fn on_this_device() -> Option<Self> {
        #[cfg(target_os = "ios")]
        {
            let dir = super::ios_widgets::shared_dir()?;
            Some(Self::new(dir, Box::new(super::ios_widgets::reload)))
        }
        #[cfg(not(target_os = "ios"))]
        None
    }

    /// The player's latest state. `song` is None when nothing is queued:
    /// the last song stays, paused.
    pub fn update(&mut self, song: Option<(&str, &NowPlaying)>, playback: Playback, show_song: bool, card: CarWords, wall: SystemTime, at: Instant) {
        let wall_ms = wall.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
        let new_song = song.is_some_and(|(id, _)| self.song.as_ref().is_none_or(|(have, _)| have != id));
        // Only a new position (or a new song) moves the clock on: the same
        // position seen again later is still true of when it was first said.
        if new_song || self.clock.is_none_or(|c| c.playback != playback) {
            self.clock = Some(Clock { playback, wall_ms });
        }
        if let Some((id, now)) = song {
            if self.song.as_ref().is_none_or(|(have, n)| have != id || n != now) {
                self.song = Some((id.to_owned(), now.clone()));
            }
        } else if let Some(c) = self.clock.as_mut()
            && let Playback::Playing(p) = c.playback
        {
            c.playback = Playback::Paused(p);
        }
        self.show_song = show_song;
        self.card = card;
        self.refresh(at);
    }

    /// The words for a song came back. Words of a song no longer playing
    /// are dropped (fast skipping). Returns whether they were taken.
    pub fn set_words(&mut self, song: &str, words: Words, at: Instant) -> bool {
        let mut forced = false;
        if self.asked.as_ref().is_some_and(|(id, _)| id == song) && self.out {
            self.out = false;
            forced = std::mem::take(&mut self.out_forced);
        }
        if self.song.as_ref().is_none_or(|(id, _)| id != song) {
            return false;
        }
        let had_timed = self.words.as_ref().is_some_and(|(id, w)| id == song && matches!(w, Words::Timed(_)));
        if matches!(words, Words::Timed(_)) || !had_timed {
            self.empty_streak = 0;
        } else {
            // One answer with less than the timed words shown is more likely
            // no signal than words that went away: keep them until a second
            // says so too, or the words were changed on purpose (a check,
            // a pick synced from another device).
            self.empty_streak = self.empty_streak.saturating_add(1);
            if !forced && self.empty_streak < 2 {
                return true;
            }
            self.empty_streak = 0;
        }
        if self.words.as_ref().is_some_and(|(id, w)| id == song && *w == words) {
            return true;
        }
        self.words = Some((song.to_owned(), words));
        self.words_rev += 1;
        self.refresh(at);
        true
    }

    /// The song whose words to look up now, if any: a new song at once,
    /// the same song every [`LOOK_AGAIN`] while it plays.
    pub fn wants_lookup(&mut self, at: Instant) -> Option<String> {
        // Nothing shows words: hidden songs, or the setting off.
        if !self.show_song || self.card == CarWords::Off {
            return None;
        }
        let (id, _) = self.song.as_ref()?;
        let playing = matches!(self.clock.map(|c| c.playback), Some(Playback::Playing(_)));
        let due = match &self.asked {
            None => true,
            Some((asked, _)) if asked != id => true,
            Some((_, when)) if self.out => at.saturating_duration_since(*when) >= LOOKUP_TIMEOUT,
            Some(_) if self.dirty => true,
            Some((_, when)) => playing && at.saturating_duration_since(*when) >= LOOK_AGAIN,
        };
        if !due {
            return None;
        }
        let new_song = self.asked.as_ref().is_none_or(|(asked, _)| asked != id);
        // A forced lookup that timed out stays forced when it's asked again.
        self.out_forced = self.dirty || (!new_song && self.out && self.out_forced);
        self.dirty = false;
        self.asked = Some((id.clone(), at));
        self.out = true;
        Some(id.clone())
    }

    /// The words of a song changed (checked again, picked, nudged): look
    /// them up again at the next chance.
    pub fn words_changed(&mut self, song: Option<&str>) {
        let ours = self.song.as_ref().is_some_and(|(id, _)| song.is_none_or(|s| s == id));
        if ours {
            // Also while a lookup is out: it may have read the old words.
            self.dirty = true;
        }
    }

    /// Writes a change held back by fast skipping once enough time passed.
    pub fn tick(&mut self, at: Instant) {
        if self.last_write.is_some_and(|t| at.saturating_duration_since(t) < MIN_GAP) {
            return;
        }
        if let Some(f) = self.pending.take() {
            self.write(f, at);
        }
    }

    fn refresh(&mut self, at: Instant) {
        let Some(file) = self.next() else { return };
        if self.last_write.is_some_and(|t| at.saturating_duration_since(t) < MIN_GAP) {
            self.pending = Some(file);
            return;
        }
        self.write(file, at);
    }

    /// The file to write, if it would read differently.
    fn next(&mut self) -> Option<WordsFile> {
        let (id, now) = self.song.clone()?;
        let clock = self.clock?;
        let (playing, position) = match clock.playback {
            Playback::Playing(p) => (true, p),
            Playback::Paused(p) => (false, p),
            Playback::Stopped => (false, 0),
        };
        let has_song = !now.title.is_empty();
        let playing = playing && has_song;
        let hidden = !self.show_song;
        let words = self.words.as_ref().filter(|(w, _)| *w == id).map(|(_, w)| w);
        let state = match words {
            _ if hidden => WordsState::None,
            None => WordsState::Looking,
            Some(Words::Timed(_)) => WordsState::Timed,
            Some(Words::Untimed) => WordsState::Untimed,
            Some(Words::None) => WordsState::None,
        };
        let shown = Visible {
            card: self.card,
            hidden,
            song: if hidden { String::new() } else { id.clone() },
            title: if hidden { String::new() } else { now.title.clone() },
            artist: if hidden { String::new() } else { now.artist.clone() },
            duration_ms: if hidden { 0 } else { now.duration_ms },
            playing,
            state,
            words_rev: if state == WordsState::Timed { self.words_rev } else { 0 },
        };
        let start = clock.wall_ms.saturating_sub(position);
        let mut changed = self.shown.as_ref() != Some(&shown);
        if !changed && playing && !hidden {
            changed = self.start_ms.is_some_and(|s| s.abs_diff(start) > SLACK_MS);
        }
        if !changed && !playing && !hidden && matches!(clock.playback, Playback::Paused(_)) {
            changed = self.paused_at.is_some_and(|p| p.abs_diff(position) > SLACK_MS);
        }
        if !changed {
            return None;
        }
        self.start_ms = playing.then_some(start);
        self.paused_at = (!playing).then_some(position);
        let lines = match words {
            Some(Words::Timed(l)) if !hidden => l.clone(),
            _ => Vec::new(),
        };
        let file = WordsFile {
            version: 1,
            card: self.card,
            has_song,
            hidden,
            song: shown.song.clone(),
            title: shown.title.clone(),
            artist: shown.artist.clone(),
            playing,
            position_ms: if hidden { 0 } else { position },
            duration_ms: shown.duration_ms,
            at: clock.wall_ms as f64 / 1000.0,
            state,
            lines,
        };
        self.shown = Some(shown);
        Some(file)
    }

    fn write(&mut self, file: WordsFile, at: Instant) {
        self.pending = None;
        self.last_write = Some(at);
        if let Err(e) = write_file(&self.dir, &file) {
            tracing::debug!("widgets: couldn't save the song's words: {e}");
            return;
        }
        (self.reload)();
    }
}

/// Writes the file whole: to a temporary file first, then moved into place,
/// so the widget never reads half of it.
pub fn write_file(dir: &std::path::Path, file: &WordsFile) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let body = serde_json::to_vec(file).map_err(std::io::Error::other)?;
    let tmp = dir.join(format!("{WORDS_FILE}.tmp"));
    std::fs::write(&tmp, body)?;
    std::fs::rename(tmp, dir.join(WORDS_FILE))
}

#[cfg(test)]
mod tests;
