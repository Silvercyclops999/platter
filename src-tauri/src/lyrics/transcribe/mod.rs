//! Lyrics transcribed on this computer (docs/IPC.md "Lyrics transcription").
//!
//! Opt-in. A speech model is downloaded once when asked (never in the
//! installer). Songs are transcribed one at a time when the user asks: one
//! song, an album, or every unreleased song without lyrics in the background.
//! The audio never leaves the machine: the file is read from the server like
//! playback reads it (or taken from the pre-cache), decoded with the player's
//! decoder and given to whisper.cpp. The result is stored as enhanced LRC in
//! `lyrics_auto` and shown with an "auto-transcribed" note.
//!
//! - [`model`]  the model files: catalogue, download, checksum, delete
//! - [`audio`]  reading the whole file behind playback, decoding to 16 kHz mono
//! - [`engine`] the recognizer (whisper.cpp in builds with `transcribe`)
//! - [`helper`] the helper process the recognizer runs in
//! - [`gpu`]    the graphics card: finding one, the setting, the check's route
//! - [`speed`]  how fast each model has been here, per device
//! - [`pace`]   threads, the busy pause and the breather between songs
//! - [`voice`]  the singing separated from the music first
//! - `voice_processor` the same without a graphics card (on a Bridge)
//! - [`setup`]  how songs are written down on each kind of device
//! - [`quiet`]  the separated voice's quiet parts, hushed and checked
//! - [`align`]  lyrics found without timing, lined up to what was heard
//! - [`lines`]  timed words to lyric lines and LRC
//! - [`store`]  the `lyrics_auto` table
//! - [`commands`] Tauri commands, events and the app's side of the traits

pub mod align;
pub mod audio;
pub mod commands;
pub mod engine;
pub mod gpu;
pub mod helper;
pub mod lines;
pub mod model;
pub mod pace;
pub mod pieces;
pub mod quiet;
pub mod score;
pub mod second;
pub mod setup;
pub mod speed;
pub mod store;
pub mod voice;
#[cfg(feature = "transcribe")]
pub mod voice_processor;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod timing_tests;

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use parking_lot::Mutex;
use serde::Serialize;
use tokio::sync::Notify;

use crate::db::DbHandle;
use crate::db::queries::now_s;
use crate::error::{AppError, AppResult};
use crate::lyrics::user;
use audio::AudioError;
use engine::{RecognizeError, Recognizer, Step, Stop};
use model::{DownloadError, ModelFetch, ModelKind, ModelStore};
use setup::VoiceOn;

/// Progress events at most this often (state changes go out at once).
const EMIT_GAP: Duration = Duration::from_millis(250);
/// A batch that can't reach the server waits this long before trying again.
const OFFLINE_RETRY: Duration = Duration::from_secs(60);
/// After repeated helper crashes.
const STOPPED: &str = "Transcribing in the background is off until Platter restarts, because the speech model kept stopping.";

/// Why the background batch is waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PauseReason {
    /// The computer is on battery power.
    Battery,
    /// The server can't be reached.
    Offline,
    /// Other programs are keeping the processor busy, a fullscreen game
    /// or presentation is in front, or the computer is running warm.
    Busy,
    /// On a Platter Bridge: outside the night hours it works in.
    Hours,
    /// A paired Platter Bridge transcribes these at night, so this
    /// computer's background batch waits.
    Bridge,
}

/// What went wrong last (shown in Settings and the lyrics view).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FailureKind {
    /// The model download failed (network or server).
    Download,
    /// The downloaded model didn't match its checksum and was deleted.
    Checksum,
    /// Not enough free disk space for the model.
    Disk,
    /// A song couldn't be read or transcribed.
    Transcribe,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Failure {
    pub kind: FailureKind,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub kind: ModelKind,
    pub size_bytes: u64,
    pub installed: bool,
    pub downloading: bool,
    /// Bytes downloaded so far (while downloading).
    pub done_bytes: u64,
    /// About how long a song took here lately, on the device used now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secs_per_song: Option<u32>,
}

/// Where the song being worked on is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Stage {
    /// Waiting for the model download to finish.
    WaitingForModel,
    /// Reading the file from the server.
    Reading,
    Decoding,
    /// The speech helper is loading the model.
    Loading,
    Transcribing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CurrentJob {
    pub track_id: String,
    pub stage: Stage,
    /// Percent of the transcribing stage.
    pub percent: u8,
    pub background: bool,
    /// Seconds since the stage or percent last moved, once that's been
    /// long enough to say so (the computer may be busy).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quiet_secs: Option<u32>,
    /// The song's title, when the library has it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Reading the song waits while music is playing (playback's downloads come first).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub waiting_for_playback: bool,
    /// The model this song uses (another than the chosen one while that downloads).
    pub model: ModelKind,
}

/// Progress through the songs asked for since the queue was last empty.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchProgress {
    pub done: usize,
    pub total: usize,
}

/// `transcribe_status` and the `transcribe://status` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscribeStatus {
    /// The Settings switch.
    pub enabled: bool,
    /// This build and this computer can transcribe.
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
    /// The model used: the one picked, else the default for this computer.
    pub model: ModelKind,
    /// A model was picked in Settings (else the default is used).
    pub model_picked: bool,
    /// The graphics card transcription uses, by name (None: the processor).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu: Option<String>,
    /// A usable graphics card on this computer, used or not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_found: Option<String>,
    pub models: Vec<ModelInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<CurrentJob>,
    /// Songs waiting (not counting the current one).
    pub queued: usize,
    /// The song that goes next.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub up_next: Option<String>,
    pub batch: BatchProgress,
    /// About how long each song of a long run takes, breather included.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secs_per_song: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paused: Option<PauseReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Failure>,
    /// The user paused the batch (songs asked for one at a time still run).
    pub user_paused: bool,
    /// Songs done with another model than the chosen one since this run
    /// started (it was downloading): "Redo" offers them again.
    pub redo: Vec<RedoInfo>,
}

/// Songs transcribed with a model other than the one chosen now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedoInfo {
    pub model: ModelKind,
    pub count: usize,
}

/// A song's file, ready to decode.
pub struct SongAudio {
    pub bytes: Vec<u8>,
    /// Container or codec, to help the probe.
    pub hint: Option<String>,
}

/// Reads a song's whole file (pre-cache first, then the server behind playback).
#[async_trait]
pub trait SongReader: Send + Sync {
    async fn read(&self, track_id: &str, cancel: &AtomicBool) -> Result<SongAudio, AudioError>;

    /// [`read`](Self::read), or Ok(None) when the file is bigger than
    /// `max_bytes` (stopping as soon as that's known, where it can).
    async fn read_up_to(&self, track_id: &str, cancel: &AtomicBool, max_bytes: u64) -> Result<Option<SongAudio>, AudioError> {
        let a = self.read(track_id, cancel).await?;
        Ok((a.bytes.len() as u64 <= max_bytes).then_some(a))
    }

    /// Playback is using the connection, so reads wait for it.
    fn yielding(&self) -> bool {
        false
    }
}

/// Where a paused batch is kept so it survives a restart.
const PAUSED_KEY: &str = "transcribe.pausedBatch";

/// A paused batch as kept.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
struct PausedBatch {
    ids: Vec<String>,
    done: usize,
    total: usize,
}

/// Whether a song already has lyrics from another source (Plex, LRCLIB when
/// on, or the user's own). Asked before transcribing an album or the batch.
#[async_trait]
pub trait OtherLyrics: Send + Sync {
    async fn has_lyrics(&self, track_id: &str) -> bool;

    /// Synced lyrics from the song's sources (its server, files next to it,
    /// LRCLIB), checked against the recording now if they haven't been.
    /// Asked before transcribing, and again each week for transcribed songs.
    async fn official_synced(&self, _track_id: &str) -> Official {
        Official::Unknown
    }
}

/// What looking for official synced lyrics found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Official {
    /// A synced set matches the recording: it's shown, no transcription needed.
    Matched,
    /// None found, or none matches.
    NoneMatched,
    /// Couldn't look (the setting or the check is off, or the user chose
    /// the transcription for this song).
    Unknown,
}

/// Songs after the playing one written down ahead of time.
pub const FOLLOW_AHEAD: usize = 2;
/// Songs after the playing one a device's ask covers ([`Transcriber::follow_asked`]).
pub const ASKED_AHEAD: usize = 5;
/// A transcribed song is looked at again for official synced lyrics this often.
pub const OFFICIAL_RECHECK_S: i64 = 7 * 24 * 3600;
/// Songs looked at per round of upkeep.
const OFFICIAL_PER_ROUND: usize = 10;
/// Stored transcriptions moved to the current timing per step.
const RETIME_BATCH: usize = 50;

/// What pauses the background batch.
#[async_trait]
pub trait Conditions: Send + Sync {
    async fn pause_reason(&self) -> Option<PauseReason>;
}

/// Results made on the user's other devices (the sync store). A song
/// transcribed elsewhere for the same file isn't transcribed again here.
#[async_trait]
pub trait SharedResults: Send + Sync {
    /// Save here a result another device made for this song's file. Some
    /// (words found) when there was one.
    async fn take(&self, track_id: &str) -> Option<bool>;
    /// A result was saved here (an empty body: no words found).
    async fn saved(&self, track_id: &str, body: &str, model: &str);
    /// A song's transcription was forgotten here.
    async fn forgot(&self, track_id: &str);
}

pub trait TranscribeEvents: Send + Sync {
    fn status(&self, s: &TranscribeStatus);
    /// A song was transcribed (`found`: words came out).
    fn done(&self, track_id: &str, found: bool);
}

#[derive(Debug, Clone)]
struct Job {
    track_id: String,
    background: bool,
    /// Skip it when another source already has lyrics.
    check_other: bool,
    /// The single song someone is waiting on ("Transcribe this song").
    now: bool,
    /// Done again: with the chosen model (it was done with another), or
    /// because this computer hears songs better now.
    redo: bool,
    /// Done again in the background: the result is kept only when it's as
    /// good as the one the song has. What this computer can do may change
    /// while songs wait (the voice couldn't be separated, another model).
    better_only: bool,
    /// Part of a long background run (the batch, Redo): it waits while a
    /// paired Bridge does that work.
    batch: bool,
    /// Asked for because it's playing or coming up next ([`Transcriber::follow`]).
    follow: bool,
}

impl Job {
    /// First words for a song that's playing or coming up: they go before
    /// better words for a song that has some.
    fn first_words_ahead(&self) -> bool {
        self.follow && !self.redo
    }
}

struct Download {
    kind: ModelKind,
    done: u64,
    cancel: Arc<AtomicBool>,
}

/// The song being worked on.
struct Running {
    job: CurrentJob,
    /// Queued because it was playing or next, not asked for.
    follow: bool,
    /// An old song done again in the background.
    redoing: bool,
    /// Someone started waiting on it after it was taken from the queue.
    hurry: bool,
    /// How it's heard ([`store::set_heard`]), once that's known.
    heard: Option<i64>,
    cancel: Stop,
    /// When the stage or percent last moved.
    moved: Instant,
}

#[derive(Default)]
struct State {
    enabled: bool,
    /// Picked in Settings (None: the default for this computer).
    model: Option<ModelKind>,
    queue: VecDeque<Job>,
    current: Option<Running>,
    batch: BatchProgress,
    paused: Option<PauseReason>,
    error: Option<Failure>,
    download: Option<Download>,
    last_emit: Option<Instant>,
    /// A progress event was held back by the emit rate.
    dirty: bool,
    /// The quiet minutes the last event said.
    quiet_said: Option<u32>,
    /// No background song starts before this (the breather).
    rest_until: Option<Instant>,
    /// Time taken by the background songs transcribed in this run, and how many.
    pace: (Duration, u32),
    /// A background song's decoded audio, kept when a song someone asked
    /// for stopped it, so it needn't be read again.
    held: Option<(String, Held)>,
    /// The user paused the batch.
    user_paused: bool,
    /// Songs done this session with a model other than the chosen one.
    other_model: Vec<(String, ModelKind)>,
    /// The paused batch as last kept in the database.
    pause_kept: Option<String>,
    /// Songs following playback leaves alone this session: cancelled by the
    /// user, or failed. Asking for one again clears it.
    follow_skip: std::collections::HashSet<String>,
    /// The next song coming up that had no words when last asked.
    next_up: Option<String>,
    /// The second listener is switched off in Settings.
    second_off: bool,
}

impl State {
    /// Queues better words for a song that has some. The next song's first
    /// words are moved in front of them, wherever they were: better words
    /// give way to those ([`Self::next_waits`]), so they must be what runs
    /// next. `again`: it was being done and gave way, so it goes before the
    /// other better ones.
    fn put_better(&mut self, job: Job, again: bool) {
        let mut at = self.queue.iter().position(|j| !j.now).unwrap_or(self.queue.len());
        if let Some(pos) = self.queue.iter().position(|j| Some(&j.track_id) == self.next_up.as_ref() && j.first_words_ahead())
            && pos > at
            && let Some(j) = self.queue.remove(pos)
        {
            self.queue.insert(at, j);
        }
        if self.queue.get(at).is_some_and(Job::first_words_ahead) {
            at += 1;
        }
        while !again && self.queue.get(at).is_some_and(|j| j.follow && j.redo) {
            at += 1;
        }
        self.queue.insert(at, job);
    }

    /// The next song still waits for its first words.
    fn next_waits(&self) -> bool {
        self.next_up.as_ref().is_some_and(|n| self.queue.iter().any(|j| j.track_id == *n && j.first_words_ahead()))
    }
}

/// A song's audio kept for later.
enum Held {
    /// Decoded, its voice not separated yet.
    Song(audio::Decoded),
    /// What the speech model hears, and whether it's the voice alone.
    Heard(Heard),
}

/// What the speech model hears: the voice alone (with the whole mix kept
/// for a second try) or the whole mix.
#[derive(Clone)]
struct Heard {
    pcm: Arc<Vec<f32>>,
    voiced: bool,
    /// As good as this computer hears it: the voice was heard, or can't be
    /// had for this song.
    best: bool,
    mix: Option<Arc<Vec<f32>>>,
}

/// The parts the service works with.
pub struct Deps {
    pub db: DbHandle,
    pub models: ModelStore,
    pub fetch: Arc<dyn ModelFetch>,
    pub recognizer: Arc<dyn Recognizer>,
    pub songs: Arc<dyn SongReader>,
    pub other: Arc<dyn OtherLyrics>,
    pub conditions: Arc<dyn Conditions>,
    pub events: Arc<dyn TranscribeEvents>,
    /// Threads, the busy check and the breather (shared with the lyrics check).
    pub pacer: Arc<pace::Pacer>,
    /// The graphics card (shared with the lyrics check and the helper).
    pub gpu: Arc<gpu::Gpu>,
    /// How fast each model has been here.
    pub speeds: Arc<speed::Speeds>,
    /// The voice separated from the music first, where the setup says so.
    pub voice: Option<VoiceDeps>,
    /// The second listener, where the setup has one.
    pub second: Option<SecondDeps>,
    /// How songs are written down here (None: as [`setup::Setup::here`] says).
    pub setup: Option<setup::Setup>,
}

/// What separating the voice needs: the separator (the speech helper) and
/// its model, downloaded quietly the first time it's wanted.
pub struct VoiceDeps {
    pub separator: Arc<dyn voice::Separator>,
    pub models: ModelStore<voice::Voice>,
}

/// What the second listener needs: its program and its model, downloaded
/// quietly the first time it's wanted.
pub struct SecondDeps {
    pub ear: Arc<dyn second::SecondEar>,
    pub models: ModelStore<second::Size>,
}

/// Songs transcribed the old way queued again per upkeep round.
const REDO_BATCH: usize = 25;
/// After a failed voice model download, the next try waits this long.
const VOICE_RETRY: Duration = Duration::from_secs(10 * 60);
/// On a processor, the voice is tried again this long after separating it
/// went wrong (a Bridge runs for months; a computer tries next session).
const VOICE_AGAIN: Duration = Duration::from_secs(24 * 3600);
/// Of the transcribing percent, the part the voice separation takes.
const VOICE_SHARE: u8 = 30;
/// And where the second listener's part starts, when there is one.
const SECOND_FROM: u8 = 65;
/// A song being done with the voice apart is finished that way when someone
/// starts waiting on it past this percent; before it, its first words are
/// written down quickly instead.
const NEARLY_DONE: u8 = 65;
struct Inner {
    deps: Deps,
    st: Mutex<State>,
    wake: Notify,
    shared: parking_lot::RwLock<Option<Arc<dyn SharedResults>>>,
    /// A paired Bridge transcribes in the background, so the batch waits.
    defer: parking_lot::RwLock<Option<Arc<dyn Fn() -> bool + Send + Sync>>>,
    voice: PartState,
    second: PartState,
}

/// The voice separation or the second listener this session.
#[derive(Default)]
struct PartState {
    /// When it last went wrong: songs are done without it from then on
    /// ([`Transcriber::off`]).
    off: Mutex<Option<Instant>>,
    fetching: AtomicBool,
    /// Ends the download under way.
    stop: AtomicBool,
    failed_at: Mutex<Option<Instant>>,
    /// Failed downloads in a row.
    failures: AtomicU32,
}

/// How the second listener did with a song.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Second {
    /// It heard the song, or there's none to ask.
    Fine,
    /// It couldn't run just now, whatever the song.
    NoRoom,
    Failed,
}

/// The transcription queue and model manager. Cheap to clone.
#[derive(Clone)]
pub struct Transcriber {
    inner: Arc<Inner>,
}

fn model_name(kind: ModelKind) -> &'static str {
    match kind {
        ModelKind::Small => "small",
        ModelKind::Medium => "medium",
        ModelKind::Turbo => "turbo",
    }
}

fn mb(bytes: u64) -> u64 {
    bytes.div_ceil(1024 * 1024)
}

impl Transcriber {
    pub fn new(deps: Deps) -> Self {
        let me = Self {
            inner: Arc::new(Inner { deps, st: Mutex::new(State::default()), wake: Notify::new(), shared: Default::default(), defer: Default::default(), voice: PartState::default(), second: PartState::default() }),
        };
        // Once the card is known (or fails), the default model and Settings follow.
        let weak = Arc::downgrade(&me.inner);
        me.inner.deps.gpu.on_found(Arc::new(move || {
            if let Some(inner) = weak.upgrade() {
                let t = Transcriber { inner };
                t.inner.wake.notify_one();
                t.emit(true);
            }
        }));
        me
    }

    /// The model used now.
    fn model(&self, st: &State) -> ModelKind {
        ModelKind::chosen(st.model, self.inner.deps.gpu.active().is_some())
    }

    /// Settings: "Use the graphics card".
    pub fn set_gpu(&self, mode: gpu::GpuMode) {
        let d = &self.inner.deps;
        if d.gpu.mode() == mode {
            return;
        }
        d.gpu.set_mode(mode);
        self.inner.wake.notify_one();
        self.emit(true);
    }

    /// Waits (a little) for the graphics card to be known, so the default
    /// model fits this computer before a download starts.
    pub async fn settle_gpu(&self) {
        let g = self.inner.deps.gpu.clone();
        if g.known() || g.mode() == gpu::GpuMode::Off {
            return;
        }
        let _ = tokio::task::spawn_blocking(move || g.wait(Duration::from_secs(25))).await;
    }

    /// Connect results from the user's other devices.
    pub fn set_shared(&self, s: Arc<dyn SharedResults>) {
        *self.inner.shared.write() = Some(s);
    }

    fn shared(&self) -> Option<Arc<dyn SharedResults>> {
        self.inner.shared.read().clone()
    }

    /// Whether a paired Bridge does the background batch now (asked each
    /// time a batch song would start, and while it waits).
    pub fn set_defer(&self, f: Arc<dyn Fn() -> bool + Send + Sync>) {
        *self.inner.defer.write() = Some(f);
        self.inner.wake.notify_one();
    }

    /// How songs are written down here now.
    fn setup(&self) -> setup::Setup {
        let d = &self.inner.deps;
        d.setup.unwrap_or_else(|| setup::Setup::here(d.gpu.active().is_some()))
    }

    fn deferring(&self) -> bool {
        self.inner.defer.read().as_ref().is_some_and(|f| f())
    }

    /// Look at the pause conditions again now (the Bridge's night hours or
    /// a Bridge coming or going).
    pub fn poke(&self) {
        self.inner.wake.notify_one();
    }

    /// Start the worker on the current runtime.
    pub fn spawn(&self) {
        let me = self.clone();
        tokio::spawn(async move {
            me.restore_pause().await;
            me.run().await
        });
        let me = self.clone();
        tokio::spawn(async move { me.upkeep().await });
    }

    /// A song is being worked on or waits.
    fn working(&self) -> bool {
        let st = self.inner.st.lock();
        st.current.is_some() || !st.queue.is_empty()
    }

    /// Idle upkeep, every little while once nothing is queued and the
    /// computer is calm: transcriptions stored with an older timing are
    /// moved into place, transcribed songs not looked at for a week are
    /// looked at for official synced lyrics again, and songs transcribed
    /// the old way are done again a few at a time.
    async fn upkeep(self) {
        let pacer = self.inner.deps.pacer.clone();
        // Rounds to skip the official look after it couldn't run.
        let mut official_wait = 0u32;
        loop {
            tokio::time::sleep(pacer.timing().upkeep).await;
            if self.working() {
                continue;
            }
            official_wait = official_wait.saturating_sub(1);
            let (retime, official, redo) = self.upkeep_due(official_wait == 0).await;
            if !retime && !official && !redo {
                // Nothing to do: the processor isn't read.
                continue;
            }
            let _readings = pacer.want();
            pacer.wait_calm().await;
            if self.working() {
                continue;
            }
            if retime {
                self.retime_old().await;
            }
            if official && self.recheck_official().await.is_none() {
                official_wait = 6;
            }
            if redo {
                self.redo_old().await;
            }
        }
    }

    /// Queues songs transcribed worse than this computer can now (the old
    /// way, or without the voice where it can be separated) to be done
    /// again in the background, the last played first, a few each round.
    /// Not while transcription is off or broken. Left to the Bridge only
    /// when this computer can't hear the voice alone either: one that can
    /// does better than the Bridge, so it redoes them itself.
    /// Returns how many were queued.
    pub async fn redo_old(&self) -> usize {
        let rec = &self.inner.deps.recognizer;
        if !self.inner.st.lock().enabled || rec.unavailable().is_some() || rec.crashed_too_often() || self.working() {
            return 0;
        }
        let voice = self.voice_model().is_some();
        if !voice && self.deferring() {
            return 0;
        }
        let kind = self.model(&self.inner.st.lock());
        // Without the model every song would fail, and count as tried.
        if self.inner.deps.models.installed(kind).is_none() {
            return 0;
        }
        let (best, model) = (self.best_now(kind), model_name(kind));
        let ids = self.inner.deps.db.read_async(move |c| store::redo_due(c, best, model, REDO_BATCH)).await.unwrap_or_else(|e| {
            tracing::warn!("old transcriptions couldn't be listed: {e}");
            Vec::new()
        });
        if ids.is_empty() {
            return 0;
        }
        tracing::info!(songs = ids.len(), "transcribing songs again with the better pipeline");
        {
            let mut st = self.inner.st.lock();
            for id in &ids {
                st.queue.push_back(Job { track_id: id.clone(), background: true, check_other: false, now: false, redo: true, better_only: true, batch: true, follow: false });
            }
            st.batch.total += ids.len();
        }
        self.inner.wake.notify_one();
        self.emit(true);
        ids.len()
    }

    /// Nothing is running or queued but old songs being done again: songs
    /// without words can be queued (they go first).
    pub fn only_redoing(&self) -> bool {
        let st = self.inner.st.lock();
        st.queue.iter().all(|j| j.redo && j.batch) && st.current.as_ref().is_none_or(|r| r.redoing)
    }

    /// Whether upkeep has work: old timing to move, songs due a look,
    /// songs to do again.
    async fn upkeep_due(&self, official: bool) -> (bool, bool, bool) {
        let before = now_s() - OFFICIAL_RECHECK_S;
        let (kind, on) = {
            let st = self.inner.st.lock();
            (self.model(&st), st.enabled)
        };
        // Off, nothing is heard again (and the voice model isn't fetched).
        let can = on && self.inner.deps.models.installed(kind).is_some();
        let (best, model) = (if can { self.best_now(kind) } else { store::HEARD_OLD }, model_name(kind));
        self.inner
            .deps
            .db
            .read_async(move |c| {
                let retime = !user::auto_timed_before(c, engine::TIMING_VERSION, 1)?.is_empty();
                let due = official && !store::official_due(c, before, 1)?.is_empty();
                let redo = can && !store::redo_due(c, best, model, 1)?.is_empty();
                Ok((retime, due, redo))
            })
            .await
            .unwrap_or((false, false, false))
    }

    /// Moves transcriptions made with an older timing into place (from the
    /// stored words, without hearing the songs again). Each is done once.
    /// Returns how many changed.
    pub async fn retime_old(&self) -> usize {
        let db = &self.inner.deps.db;
        let mut moved = 0;
        // Bounded: a row that keeps changing underneath can't hold this up.
        for _ in 0..10_000 {
            let rows = match db.read_async(|c| user::auto_timed_before(c, engine::TIMING_VERSION, RETIME_BATCH)).await {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!("old transcriptions couldn't be read: {e}");
                    break;
                }
            };
            if rows.is_empty() {
                break;
            }
            let done = db
                .write_async(move |c| {
                    let mut n = 0;
                    for (id, body) in rows {
                        let new = lines::retime_v1(&body);
                        if user::retimed(c, &id, &body, new.as_deref(), engine::TIMING_VERSION)? && new.is_some() {
                            n += 1;
                        }
                    }
                    Ok(n)
                })
                .await;
            match done {
                Ok(n) => moved += n,
                Err(e) => {
                    tracing::warn!("old transcriptions couldn't be moved: {e}");
                    break;
                }
            }
            tokio::task::yield_now().await;
        }
        if moved > 0 {
            tracing::info!(moved, "transcriptions moved to the current timing");
        }
        moved
    }

    /// Transcribed songs due a look for official synced lyrics, a few per
    /// round, stopping as soon as a song is asked for. How many now show
    /// official lyrics; None when the look couldn't run.
    pub async fn recheck_official(&self) -> Option<usize> {
        let d = &self.inner.deps;
        let before = now_s() - OFFICIAL_RECHECK_S;
        let due = d.db.read_async(move |c| store::official_due(c, before, OFFICIAL_PER_ROUND)).await.unwrap_or_default();
        let mut matched = 0;
        for id in due {
            if self.working() {
                break;
            }
            let found = d.other.official_synced(&id).await;
            if found == Official::Unknown {
                // The check can't run now: looked at again later.
                return None;
            }
            if found == Official::Matched {
                tracing::info!("official synced lyrics now shown in place of a transcription");
                matched += 1;
            }
            let now = now_s();
            let _ = d.db.write_async(move |c| store::official_checked(c, &id, now)).await;
        }
        Some(matched)
    }

    /// Settings: the switch and the chosen model. Turning it off stops
    /// everything (queue, current song, a download).
    pub fn set_options(&self, enabled: bool, model: Option<ModelKind>) {
        {
            let mut st = self.inner.st.lock();
            let changed = st.enabled != enabled || st.model != model;
            st.enabled = enabled;
            st.model = model;
            if !enabled {
                Self::stop_all(&mut st);
                if let Some(d) = st.download.take() {
                    d.cancel.store(true, Ordering::Relaxed);
                }
                for part in [&self.inner.voice, &self.inner.second] {
                    part.stop.store(true, Ordering::SeqCst);
                }
            }
            if !changed {
                return;
            }
        }
        self.inner.wake.notify_one();
        self.emit(true);
    }

    /// Settings: "Processor use", "Pause while the computer is busy" and
    /// "Work faster while I'm away".
    pub fn set_pace(&self, usage: pace::ProcessorUse, pause_when_busy: bool, faster_away: bool) {
        self.inner.deps.pacer.set_options(usage, pause_when_busy, faster_away);
        self.inner.wake.notify_one();
    }

    fn stop_all(st: &mut State) {
        st.queue.clear();
        if let Some(r) = &st.current {
            r.cancel.now();
        }
        st.batch = BatchProgress::default();
        st.paused = None;
        st.user_paused = false;
    }

    /// Pause the batch: the song in progress stops at the speech library's
    /// next check and goes back in the queue; the queue and progress stay,
    /// across a restart too. Songs asked for one at a time still run.
    pub fn pause(&self) {
        self.inner.st.lock().user_paused = true;
        self.inner.wake.notify_one();
        self.emit(true);
    }

    /// Carry on with a paused batch.
    pub fn resume(&self) {
        self.inner.st.lock().user_paused = false;
        self.inner.wake.notify_one();
        self.emit(true);
    }

    /// The batch as kept while paused (None: nothing to keep).
    fn pause_snapshot(st: &State) -> Option<PausedBatch> {
        if !st.user_paused {
            return None;
        }
        let mut ids: Vec<String> = st.current.iter().map(|r| r.job.track_id.clone()).collect();
        ids.extend(st.queue.iter().filter(|j| !j.now).map(|j| j.track_id.clone()));
        ids.dedup();
        (!ids.is_empty()).then_some(PausedBatch { ids, done: st.batch.done, total: st.batch.total })
    }

    /// Keeps the paused batch in the database when it changed.
    fn keep_pause(&self) {
        let body = {
            let mut st = self.inner.st.lock();
            let body = Self::pause_snapshot(&st).and_then(|p| serde_json::to_string(&p).ok()).unwrap_or_default();
            // Nothing kept by this run yet: what's there is the last run's
            // paused batch, which [`Self::restore_pause`] may still need.
            if st.pause_kept.as_deref().unwrap_or_default() == body {
                return;
            }
            st.pause_kept = Some(body.clone());
            body
        };
        if let Err(e) = self.inner.deps.db.write(|c| crate::db::store::kv_set(c, PAUSED_KEY, &body)) {
            tracing::warn!("paused transcription batch not kept: {e}");
        }
    }

    /// A batch paused before the last restart comes back, still paused.
    async fn restore_pause(&self) {
        let kept = self.inner.deps.db.read_async(|c| crate::db::store::kv_get(c, PAUSED_KEY)).await.ok().flatten();
        let Some(p) = kept.filter(|b| !b.is_empty()).and_then(|b| serde_json::from_str::<PausedBatch>(&b).ok()) else { return };
        {
            let mut st = self.inner.st.lock();
            for id in &p.ids {
                if !st.queue.iter().any(|j| &j.track_id == id) {
                    st.queue.push_back(Job { track_id: id.clone(), background: true, check_other: true, now: false, redo: false, better_only: false, batch: true, follow: false });
                }
            }
            st.batch = BatchProgress { done: p.done.min(p.total), total: p.total.max(p.ids.len()) };
            st.user_paused = true;
            st.pause_kept = serde_json::to_string(&p).ok();
        }
        self.inner.wake.notify_one();
        self.emit(true);
    }

    /// Songs done with another model than the chosen one go again with it.
    /// Returns how many were queued.
    pub fn redo_other_model(&self) -> AppResult<usize> {
        self.check_background()?;
        let added = {
            let mut st = self.inner.st.lock();
            let chosen = self.model(&st);
            if self.inner.deps.models.installed(chosen).is_none() {
                return Err(AppError::Invalid("Wait for the model download to finish first.".into()));
            }
            let ids: Vec<String> = st.other_model.iter().filter(|(_, k)| *k != chosen).map(|(id, _)| id.clone()).collect();
            let mut added = 0;
            for id in ids {
                if st.queue.iter().any(|j| j.track_id == id) || st.current.as_ref().is_some_and(|r| r.job.track_id == id) {
                    continue;
                }
                st.queue.push_back(Job { track_id: id, background: true, check_other: false, now: false, redo: true, better_only: false, batch: true, follow: false });
                added += 1;
            }
            st.batch.total += added;
            added
        };
        self.inner.wake.notify_one();
        self.emit(true);
        Ok(added)
    }

    pub fn status(&self) -> TranscribeStatus {
        let reason = self.inner.deps.recognizer.unavailable();
        let d = &self.inner.deps;
        let st = self.inner.st.lock();
        if st.enabled && reason.is_none() {
            d.gpu.look();
        }
        let card = d.gpu.active();
        let on_gpu = card.is_some();
        let models = ModelKind::ALL
            .iter()
            .filter_map(|k| self.inner.deps.models.spec(*k).map(|s| (k, s)))
            .map(|(k, s)| {
                let dl = st.download.as_ref().filter(|d| d.kind == *k);
                ModelInfo {
                    kind: *k,
                    size_bytes: s.size,
                    installed: self.inner.deps.models.installed(*k).is_some(),
                    downloading: dl.is_some(),
                    done_bytes: dl.map_or(0, |d| d.done),
                    secs_per_song: d.speeds.secs_per_song(*k, on_gpu),
                }
            })
            .collect();
        TranscribeStatus {
            enabled: st.enabled,
            available: reason.is_none(),
            unavailable_reason: reason,
            model: ModelKind::chosen(st.model, on_gpu),
            model_picked: st.model.is_some(),
            gpu: card.map(|c| c.name),
            gpu_found: d.gpu.device().map(|c| c.name),
            models,
            current: st.current.as_ref().map(|r| {
                let quiet = r.moved.elapsed();
                let said = quiet >= self.inner.deps.pacer.timing().stuck;
                CurrentJob { quiet_secs: said.then_some(quiet.as_secs() as u32), ..r.job.clone() }
            }),
            queued: st.queue.len(),
            up_next: st.queue.front().map(|j| j.track_id.clone()),
            batch: st.batch,
            secs_per_song: (st.batch.total > 1 && st.pace.1 > 0).then(|| (st.pace.0.as_secs() / st.pace.1 as u64) as u32),
            paused: st.paused,
            error: st.error.clone(),
            user_paused: st.user_paused,
            redo: {
                let chosen = ModelKind::chosen(st.model, on_gpu);
                let mut out: Vec<RedoInfo> = Vec::new();
                for (_, k) in st.other_model.iter().filter(|(_, k)| *k != chosen) {
                    match out.iter_mut().find(|r| r.model == *k) {
                        Some(r) => r.count += 1,
                        None => out.push(RedoInfo { model: *k, count: 1 }),
                    }
                }
                out
            },
        }
    }

    fn emit(&self, force: bool) {
        {
            let mut st = self.inner.st.lock();
            let now = Instant::now();
            if !force && st.last_emit.is_some_and(|t| now.duration_since(t) < EMIT_GAP) {
                // Sent by the next tick instead.
                st.dirty = true;
                return;
            }
            st.last_emit = Some(now);
            st.dirty = false;
        }
        self.keep_pause();
        let s = self.status();
        self.inner.st.lock().quiet_said = s.current.as_ref().and_then(|c| c.quiet_secs).map(|q| q / 60);
        self.inner.deps.events.status(&s);
    }

    /// While a song runs: sends progress the emit rate held back, and says
    /// when it has gone quiet (then each minute it stays quiet).
    fn tick(&self) {
        let (dirty, quiet_changed) = {
            let st = self.inner.st.lock();
            let quiet = st.current.as_ref().and_then(|r| {
                let q = r.moved.elapsed();
                (q >= self.inner.deps.pacer.timing().stuck).then_some(q.as_secs() as u32 / 60)
            });
            (st.dirty, quiet != st.quiet_said)
        };
        if quiet_changed {
            self.emit(true);
        } else if dirty {
            self.emit(false);
        }
    }

    fn check_usable(&self) -> AppResult<()> {
        if let Some(r) = self.inner.deps.recognizer.unavailable() {
            return Err(AppError::Invalid(r));
        }
        if !self.inner.st.lock().enabled {
            return Err(AppError::Invalid("Turn on transcription in Settings first.".into()));
        }
        Ok(())
    }

    /// Albums and the batch also stop for the session after repeated crashes.
    fn check_background(&self) -> AppResult<()> {
        self.check_usable()?;
        if self.inner.deps.recognizer.crashed_too_often() {
            return Err(AppError::Invalid(STOPPED.into()));
        }
        Ok(())
    }

    // ------------------------------------------------------------ models

    /// Start downloading a model. Progress and the outcome arrive as status events.
    pub fn download_model(&self, kind: ModelKind) -> AppResult<()> {
        if let Some(r) = self.inner.deps.recognizer.unavailable() {
            return Err(AppError::Invalid(r));
        }
        if self.inner.deps.models.spec(kind).is_none() {
            return Err(AppError::Invalid("unknown model".into()));
        }
        if self.inner.deps.models.installed(kind).is_some() {
            return Ok(());
        }
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut st = self.inner.st.lock();
            if st.download.is_some() {
                return Err(AppError::Invalid("A model is already downloading.".into()));
            }
            st.download = Some(Download { kind, done: 0, cancel: cancel.clone() });
            st.error = None;
        }
        self.emit(true);
        let me = self.clone();
        tokio::spawn(async move {
            let progress = {
                let me = me.clone();
                move |done: u64, _total: u64| {
                    if let Some(d) = me.inner.st.lock().download.as_mut() {
                        d.done = done;
                    }
                    me.emit(false);
                }
            };
            let res = me.inner.deps.models.download(kind, me.inner.deps.fetch.as_ref(), &cancel, &progress).await;
            {
                let mut st = me.inner.st.lock();
                st.download = None;
                st.error = match res {
                    Ok(_) => None,
                    Err(e) => Self::download_failure(e),
                };
                if st.error.is_some() {
                    // Songs waiting for this model can't go ahead.
                    let waiting = st.current.as_ref().is_some_and(|r| r.job.stage == Stage::WaitingForModel);
                    if waiting {
                        Self::stop_all(&mut st);
                    }
                }
            }
            me.inner.wake.notify_one();
            me.emit(true);
        });
        Ok(())
    }

    fn download_failure(e: DownloadError) -> Option<Failure> {
        let f = |kind, message: String| Some(Failure { kind, message, track_id: None });
        match e {
            DownloadError::Cancelled => None,
            DownloadError::Network(m) => {
                tracing::info!("model download failed: {m}");
                f(FailureKind::Download, "The model download failed. Check your connection and try again.".into())
            }
            DownloadError::Io(m) => {
                tracing::warn!("model download couldn't be saved: {m}");
                f(FailureKind::Download, "The model couldn't be saved on this computer. Try again.".into())
            }
            DownloadError::Checksum => f(
                FailureKind::Checksum,
                "The downloaded model didn't match its checksum, so it was deleted. Try again.".into(),
            ),
            DownloadError::Disk { needed, free } => f(
                FailureKind::Disk,
                format!("Not enough free space. The model needs {} MB free and {} MB is available.", mb(needed), mb(free)),
            ),
        }
    }

    pub fn cancel_download(&self) {
        if let Some(d) = self.inner.st.lock().download.as_ref() {
            d.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub fn delete_model(&self, kind: ModelKind) -> AppResult<()> {
        {
            let st = self.inner.st.lock();
            if st.download.as_ref().is_some_and(|d| d.kind == kind) {
                return Err(AppError::Invalid("Cancel the download first.".into()));
            }
            if st.current.is_some() && self.model(&st) == kind {
                return Err(AppError::Invalid("Cancel transcription first.".into()));
            }
        }
        self.inner.deps.recognizer.unload();
        self.inner.deps.models.delete(kind)?;
        self.emit(true);
        Ok(())
    }

    // ------------------------------------------------------------ queue

    /// Queue songs. Songs asked for now go before the background batch; a
    /// single song goes first. Returns how many were added.
    fn enqueue(&self, ids: Vec<String>, background: bool, check_other: bool, front: bool) -> AppResult<usize> {
        self.enqueue_as(ids, background, check_other, front, false, false, false)
    }

    /// `rush`: a song followed for playback that someone is waiting on.
    #[allow(clippy::too_many_arguments)]
    fn enqueue_as(&self, ids: Vec<String>, background: bool, check_other: bool, front: bool, batch: bool, follow: bool, rush: bool) -> AppResult<usize> {
        if front { self.check_usable()? } else { self.check_background()? }
        let start_download = {
            let mut st = self.inner.st.lock();
            // Following playback keeps a failure on screen until someone acts.
            // Cleared before a download starts: one that fails at once says so.
            if !follow {
                st.error = None;
            }
            self.inner.deps.models.installed(self.model(&st)).is_none() && st.download.is_none()
        };
        if start_download {
            let model = self.model(&self.inner.st.lock());
            self.download_model(model)?;
        }
        let added = {
            let mut st = self.inner.st.lock();
            let mut added = 0;
            let mut fronts = Vec::new();
            for id in ids {
                if !follow {
                    st.follow_skip.remove(&id);
                }
                if let Some(r) = st.current.as_mut().filter(|r| r.job.track_id == id) {
                    // Asked for while it runs for playback: it's the user's now.
                    r.follow &= follow;
                    // Someone waits on it now: if it's still waiting for a
                    // calm computer itself, it stops doing that.
                    r.hurry |= front && (!follow || rush);
                    continue;
                }
                if let Some(pos) = st.queue.iter().position(|j| j.track_id == id) {
                    let queued = &st.queue[pos];
                    // Asked for while queued for playback: it becomes the user's.
                    let claimed = queued.follow && !follow;
                    if (background || !queued.background) && !claimed {
                        continue;
                    }
                    // Asked for now: lift it out of the batch.
                    st.queue.remove(pos);
                    st.batch.total = st.batch.total.saturating_sub(1);
                }
                // A song followed for playback goes first but waits like
                // background work (the pause, a busy computer), unless it's
                // rushed. Said here, not after: the worker can take the song
                // the moment it's queued.
                let job = Job { track_id: id, background, check_other, now: front && (!follow || rush), redo: false, better_only: false, batch, follow };
                if front {
                    fronts.push(job);
                } else if background {
                    // Songs without words go before ones done again.
                    let at = st.queue.iter().position(|j| j.redo && j.batch).unwrap_or(st.queue.len());
                    st.queue.insert(at, job);
                } else {
                    let at = st.queue.iter().position(|j| j.background).unwrap_or(st.queue.len());
                    st.queue.insert(at, job);
                }
                added += 1;
            }
            for job in fronts.into_iter().rev() {
                st.queue.push_front(job);
            }
            st.batch.total += added;
            added
        };
        self.inner.wake.notify_one();
        self.emit(true);
        Ok(added)
    }

    /// One song, now (the lyrics view's "Transcribe this song").
    pub fn transcribe_track(&self, track_id: &str) -> AppResult<()> {
        self.enqueue(vec![track_id.to_owned()], false, false, true).map(|_| ())
    }

    /// One song in the background, when transcription is on and its model
    /// is installed (every lyrics candidate disagreed with the recording).
    /// Never downloads a model or says anything when it can't.
    pub fn transcribe_quietly(&self, track_id: &str) {
        let ready = {
            let st = self.inner.st.lock();
            st.enabled && self.inner.deps.models.installed(self.model(&st)).is_some()
        };
        let rec = &self.inner.deps.recognizer;
        if ready && rec.unavailable().is_none() && !rec.crashed_too_often() {
            let _ = self.enqueue(vec![track_id.to_owned()], true, false, false);
        }
    }

    /// Playback moved on: the playing song and the ones coming up next that
    /// have no lyrics are written down, the playing one first, so lyrics are
    /// there without anyone asking. Songs an earlier call queued that are no
    /// longer playing or next leave the queue (one already being worked on
    /// finishes). Quiet: does nothing when transcription is off or can't
    /// run here. The model downloads the first time it's needed.
    pub async fn follow(&self, playing: Option<String>, next: Vec<String>) {
        self.follow_as(playing, next, FOLLOW_AHEAD, false).await
    }

    /// A device that can't write lyrics down itself asked for these (on a
    /// Bridge): like following playback, with more songs ahead, and the
    /// playing one done as a song someone is waiting on (all its threads,
    /// in front of the night batch, no wait for a busy server).
    pub async fn follow_asked(&self, playing: Option<String>, next: Vec<String>) {
        self.follow_as(playing, next, ASKED_AHEAD, true).await
    }

    /// Whether songs are written down on this device as they play
    /// (transcription on, and it can run here).
    pub fn writes_here(&self) -> bool {
        let rec = &self.inner.deps.recognizer;
        self.inner.st.lock().enabled && rec.unavailable().is_none() && !rec.crashed_too_often()
    }

    /// Whether songs written down here hear the voice apart from the music
    /// (a graphics card in use, and the separation hasn't failed this
    /// session): the words land on the beat better than from the mix.
    pub fn hears_voice(&self) -> bool {
        let d = &self.inner.deps;
        self.writes_here() && d.voice.is_some() && self.setup().voice == VoiceOn::GraphicsCard && !self.off(&self.inner.voice) && d.gpu.active().is_some()
    }

    async fn follow_as(&self, playing: Option<String>, next: Vec<String>, ahead: usize, rush: bool) {
        let rec = &self.inner.deps.recognizer;
        if !self.inner.st.lock().enabled || rec.unavailable().is_some() || rec.crashed_too_often() {
            return;
        }
        let mut wanted: Vec<String> = Vec::new();
        for id in playing.iter().chain(next.iter().take(ahead)) {
            if !wanted.contains(id) {
                wanted.push(id.clone());
            }
        }
        {
            let mut st = self.inner.st.lock();
            let before = st.queue.len();
            st.queue.retain(|j| !j.follow || wanted.contains(&j.track_id));
            let dropped = before - st.queue.len();
            st.batch.total = st.batch.total.saturating_sub(dropped);
            // Skipped past: a song being done only for playback stops.
            if let Some(r) = st.current.as_ref().filter(|r| r.follow && !wanted.contains(&r.job.track_id)) {
                r.cancel.now();
            }
            wanted.retain(|id| !st.follow_skip.contains(id));
        }
        let d = &self.inner.deps;
        let mut need = Vec::new();
        for id in wanted {
            let done = {
                let id = id.clone();
                d.db.read_async(move |c| store::done(c, &id)).await.unwrap_or(false)
            };
            if !done && !d.other.has_lyrics(&id).await {
                need.push(id);
            }
        }
        let playing = playing.filter(|p| need.first() == Some(p));
        let next: Vec<String> = need.into_iter().filter(|id| Some(id) != playing.as_ref()).collect();
        if let Some(id) = playing {
            // Coming up before, playing now: it goes to the front.
            {
                let mut st = self.inner.st.lock();
                if let Some(pos) = st.queue.iter().position(|j| j.follow && j.track_id == id) {
                    st.queue.remove(pos);
                    st.batch.total = st.batch.total.saturating_sub(1);
                }
            }
            let _ = self.enqueue_as(vec![id], false, true, true, false, true, rush);
        }
        if !next.is_empty() {
            let first = next[0].clone();
            let _ = self.enqueue_as(next, false, true, false, false, true, false);
            // The next song's first words go before better ones for songs
            // that have some.
            let mut st = self.inner.st.lock();
            let better = st.queue.iter().position(|j| j.follow && j.redo);
            let waits = st.queue.iter().position(|j| j.track_id == first && j.first_words_ahead());
            if let (Some(better), Some(waits)) = (better, waits)
                && better < waits
                && let Some(j) = st.queue.remove(waits)
            {
                st.queue.insert(better, j);
            }
            st.next_up = Some(first);
        }
    }

    /// An album's songs without lyrics.
    pub async fn transcribe_album(&self, album_id: &str) -> AppResult<usize> {
        self.check_background()?;
        self.settle_gpu().await;
        let id = album_id.to_owned();
        let ids = self
            .inner
            .deps
            .db
            .read_async(move |c| {
                let all = store::album_tracks(c, &id)?;
                let mut out = Vec::new();
                for t in all {
                    if !store::done(c, &t)? {
                        out.push(t);
                    }
                }
                Ok(out)
            })
            .await?;
        self.enqueue(ids, false, true, false)
    }

    /// Every unreleased song without lyrics, in the background.
    pub async fn transcribe_unreleased(&self) -> AppResult<usize> {
        self.check_background()?;
        self.settle_gpu().await;
        let ids = self.inner.deps.db.read_async(store::unreleased_todo).await?;
        self.enqueue_as(ids, true, true, false, true, false, false)
    }

    /// These songs in the background, skipping any with lyrics from another
    /// source (the Bridge's night run). Returns how many were added.
    pub fn transcribe_background(&self, ids: Vec<String>) -> AppResult<usize> {
        self.enqueue(ids, true, true, false)
    }

    /// Cancel one song (queued or running), or everything.
    pub fn cancel(&self, track_id: Option<&str>) {
        {
            let mut st = self.inner.st.lock();
            match track_id {
                None => {
                    let followed: Vec<String> = st
                        .queue
                        .iter()
                        .filter(|j| j.follow)
                        .map(|j| j.track_id.clone())
                        .chain(st.current.as_ref().filter(|r| r.follow).map(|r| r.job.track_id.clone()))
                        .collect();
                    st.follow_skip.extend(followed);
                    Self::stop_all(&mut st)
                }
                Some(id) => {
                    st.follow_skip.insert(id.to_owned());
                    let before = st.queue.len();
                    st.queue.retain(|j| j.track_id != id);
                    let removed = before - st.queue.len();
                    st.batch.total = st.batch.total.saturating_sub(removed);
                    if let Some(r) = &st.current
                        && r.job.track_id == id
                    {
                        // The helper gets about a second to stop.
                        r.cancel.now();
                    }
                }
            }
        }
        self.inner.wake.notify_one();
        self.emit(true);
    }

    /// Forget a song's transcription.
    pub async fn forget(&self, track_id: &str) -> AppResult<bool> {
        let id = track_id.to_owned();
        let had = self.inner.deps.db.write_async(move |c| store::forget(c, &id)).await?;
        if let Some(s) = self.shared() {
            s.forgot(track_id).await;
        }
        Ok(had)
    }

    // ------------------------------------------------------------ worker

    async fn run(self) {
        // Held while background songs wait or run (the busy check reads the
        // processor only then).
        let mut pace: Option<pace::PaceGuard> = None;
        loop {
            let notified = self.inner.wake.notified();
            // A breather between background songs so the processor cools down.
            let rest = {
                let st = self.inner.st.lock();
                match (st.enabled, st.queue.front(), st.rest_until) {
                    (true, Some(j), Some(until)) if !j.now && !j.follow => until.checked_duration_since(Instant::now()),
                    _ => None,
                }
            };
            if let Some(d) = rest.filter(|d| !d.is_zero()) {
                if pace.is_none() {
                    pace = Some(self.inner.deps.pacer.want());
                }
                tokio::select! {
                    _ = tokio::time::sleep(d) => {}
                    _ = notified => {}
                }
                continue;
            }
            // Left to a paired Bridge: other songs go before the batch.
            let deferring = self.deferring();
            let job = {
                let mut st = self.inner.st.lock();
                // Paused: only songs asked for one at a time.
                let at = if !st.enabled {
                    None
                } else if st.user_paused {
                    st.queue.iter().position(|j| j.now)
                } else if deferring {
                    st.queue.iter().position(|j| !j.batch).or((!st.queue.is_empty()).then_some(0))
                } else {
                    (!st.queue.is_empty()).then_some(0)
                };
                let job = at.and_then(|i| st.queue.remove(i));
                job.map(|j| {
                    let background_left = !j.now || st.queue.iter().any(|q| !q.now);
                    (j, background_left)
                })
            };
            match job {
                Some((job, background_left)) => {
                    if !background_left {
                        drop(pace.take());
                    } else if pace.is_none() {
                        pace = Some(self.inner.deps.pacer.want());
                    }
                    self.process(job).await
                }
                None => {
                    drop(pace.take());
                    {
                        let mut st = self.inner.st.lock();
                        if st.queue.is_empty() && st.current.is_none() {
                            st.batch = BatchProgress::default();
                            st.paused = None;
                            st.rest_until = None;
                            st.pace = (Duration::ZERO, 0);
                            st.held = None;
                        }
                    }
                    self.inner.deps.recognizer.unload();
                    self.emit(true);
                    notified.await;
                }
            }
        }
    }

    /// Whether reading the song waits for playback (said while reading only).
    fn set_waiting(&self, yielding: bool) {
        let changed = {
            let mut st = self.inner.st.lock();
            let Some(r) = st.current.as_mut() else { return };
            let w = yielding && r.job.stage == Stage::Reading;
            let changed = r.job.waiting_for_playback != w;
            r.job.waiting_for_playback = w;
            changed
        };
        if changed {
            self.emit(true);
        }
    }

    fn set_stage(&self, stage: Stage, percent: u8) {
        let new_stage = {
            let mut st = self.inner.st.lock();
            let Some(r) = st.current.as_mut() else { return };
            let new_stage = r.job.stage != stage;
            if new_stage || r.job.percent != percent {
                r.moved = Instant::now();
            }
            r.job.stage = stage;
            r.job.percent = percent;
            new_stage
        };
        // Stage changes go out at once, percents at the emit rate.
        self.emit(new_stage);
    }

    /// The speech helper's progress, as the stage and percent.
    /// The helper's progress shown as `from`..`to` of the transcribing percent.
    fn helper_steps(&self, from: u8, to: u8) -> engine::Progress {
        let me = self.clone();
        Arc::new(move |step| match step {
            Step::Loading => me.set_stage(Stage::Loading, from),
            Step::Percent(p) => me.set_stage(Stage::Transcribing, from + ((to - from) as u32 * p.min(100) as u32 / 100) as u8),
        })
    }

    /// This part went wrong, so it isn't tried now: for the rest
    /// of the session on a graphics card, for a day on a processor.
    fn off(&self, part: &PartState) -> bool {
        let on = self.setup().voice;
        part.off.lock().is_some_and(|t| on != VoiceOn::Processor || t.elapsed() < VOICE_AGAIN)
    }

    /// Whether this song's first words come from the song as it is: someone
    /// is waiting on it (or will be soon), and hearing the voice apart takes
    /// a while here. The better words follow ([`Self::add_better`]).
    fn quick_first(&self, job: &Job) -> bool {
        !job.redo && (job.now || job.follow) && self.setup().voice == VoiceOn::Processor && self.voice_model().is_some()
    }

    /// The song's first words are written down: it's heard again with the
    /// voice apart. The next song's first words go before that, so it never
    /// starts without any. Skipped past, it's left for the night.
    fn add_better(&self, st: &mut State, track_id: &str) {
        let job = Job { track_id: track_id.to_owned(), background: false, check_other: false, now: false, redo: true, better_only: true, batch: false, follow: true };
        st.put_better(job, false);
        st.batch.total += 1;
    }

    /// Threads for a song on the processor, and whether they're more than
    /// usual because nobody's there. The better words for a song being
    /// listened to get as many as its first ones did.
    fn threads(&self, job: &Job) -> (usize, bool) {
        self.inner.deps.pacer.threads_boosted(job.now || job.follow && job.redo)
    }

    /// The voice model, when this song's voice should be separated. Starts
    /// its download when it's missing (that song is heard as it is).
    fn voice_model(&self) -> Option<std::path::PathBuf> {
        let d = &self.inner.deps;
        let on = self.setup().voice;
        let v = d.voice.as_ref().filter(|_| on != VoiceOn::Nowhere)?;
        if self.off(&self.inner.voice) || on == VoiceOn::GraphicsCard && d.gpu.active().is_none() {
            return None;
        }
        self.fetched(&v.models, voice::Voice::Demucs, |i| &i.voice, "voice")
    }

    /// The second listener's model, when this computer has one and the
    /// voice, whose times and cuts it goes by, is heard apart. Starts its
    /// download when it's missing.
    fn second_model(&self) -> Option<std::path::PathBuf> {
        let d = &self.inner.deps;
        let size = self.setup().second?;
        let s = d.second.as_ref().filter(|s| s.ear.ready())?;
        self.voice_model()?;
        if self.inner.st.lock().second_off || self.off(&self.inner.second) {
            return None;
        }
        self.fetched(&s.models, size, |i| &i.second, "second listener's")
    }

    /// The best this computer can do for a song now.
    fn best_now(&self, kind: ModelKind) -> i64 {
        store::heard_now(kind, self.voice_model().is_some(), self.second_model().is_some())
    }

    /// The file of a model that's fetched quietly: None starts its download
    /// unless one runs or just failed.
    fn fetched<K: Copy + PartialEq + std::fmt::Debug + Send + Sync + 'static>(
        &self,
        models: &ModelStore<K>,
        kind: K,
        part: fn(&Inner) -> &PartState,
        what: &'static str,
    ) -> Option<std::path::PathBuf> {
        if let Some(p) = models.installed(kind) {
            return Some(p);
        }
        let state = part(&self.inner);
        // Longer and longer between tries: each starts from the beginning.
        let wait = VOICE_RETRY * (1 << (state.failures.load(Ordering::SeqCst).clamp(1, 7) - 1));
        let recent = state.failed_at.lock().is_some_and(|t| t.elapsed() < wait);
        if !recent && !state.fetching.swap(true, Ordering::SeqCst) {
            state.stop.store(false, Ordering::SeqCst);
            let (me, models, fetch) = (self.clone(), models.clone(), self.inner.deps.fetch.clone());
            tokio::spawn(async move {
                /// Clears `fetching` however the download ends.
                struct Done(Transcriber, fn(&Inner) -> &PartState);
                impl Drop for Done {
                    fn drop(&mut self) {
                        (self.1)(&self.0.inner).fetching.store(false, Ordering::SeqCst);
                    }
                }
                let me = Done(me, part);
                tracing::info!("downloading the {what} model");
                let state = part(&me.0.inner);
                match models.download(kind, &*fetch, &state.stop, &|_, _| {}).await {
                    Ok(_) => {
                        state.failures.store(0, Ordering::SeqCst);
                        tracing::info!("the {what} model is ready");
                    }
                    Err(model::DownloadError::Cancelled) => tracing::info!("the {what} model isn't wanted any more"),
                    Err(e) => {
                        tracing::warn!("the {what} model didn't download: {e:?}");
                        state.failures.fetch_add(1, Ordering::SeqCst);
                        *state.failed_at.lock() = Some(Instant::now());
                    }
                }
            });
        }
        None
    }

    fn fail(&self, track_id: &str, message: &str) {
        self.inner.st.lock().error =
            Some(Failure { kind: FailureKind::Transcribe, message: message.to_owned(), track_id: Some(track_id.to_owned()) });
    }

    async fn process(&self, job: Job) {
        let cancel = Stop::new();
        {
            let mut st = self.inner.st.lock();
            let current = CurrentJob {
                track_id: job.track_id.clone(),
                stage: Stage::Reading,
                percent: 0,
                background: job.background,
                quiet_secs: None,
                title: self.inner.deps.db.read(|c| store::title(c, &job.track_id)).ok().flatten(),
                waiting_for_playback: false,
                model: self.model(&st),
            };
            st.current = Some(Running { job: current, follow: job.follow, redoing: job.redo && job.batch, hurry: false, heard: None, cancel: cancel.clone(), moved: Instant::now() });
        }
        self.emit(true);
        let started = Instant::now();
        let outcome = self.work(&job, &cancel).await;
        let ended = matches!(outcome, Outcome::Skipped | Outcome::Failed);
        let quick_first = matches!(outcome, Outcome::Done) && self.quick_first(&job);
        let (kind, heard) = {
            let mut st = self.inner.st.lock();
            let ran = st.current.take();
            let ran_id = job.track_id.clone();
            let how = ran.as_ref().map_or_else(|| (self.model(&st), None), |r| (r.job.model, r.heard));
            // Someone waits on it now: it goes back as a song asked for.
            let job = match ran.filter(|r| r.hurry) {
                Some(r) => Job { background: false, now: true, batch: false, follow: r.follow, ..job.clone() },
                None => job.clone(),
            };
            // After the songs someone is waiting on (and, in the background,
            // after the ones coming up next).
            let at = st.queue.iter().position(|j| if job.background { j.background } else { !j.now }).unwrap_or(st.queue.len());
            if matches!(outcome, Outcome::Done) && !job.now {
                let rest = self.inner.deps.pacer.timing().rest;
                st.rest_until = Some(Instant::now() + rest);
                st.pace.0 += started.elapsed() + rest;
                st.pace.1 += 1;
            }
            match outcome {
                Outcome::Retry if !job.now => st.queue.push_back(job),
                Outcome::Again if job.redo && job.follow && !job.now => st.put_better(job, true),
                Outcome::Again | Outcome::Retry => st.queue.insert(at, job),
                Outcome::Cancelled => {
                    // Its audio isn't needed again.
                    if st.held.as_ref().is_some_and(|h| h.0 == job.track_id) {
                        st.held = None;
                    }
                }
                Outcome::Done | Outcome::Skipped | Outcome::Failed => {
                    st.batch.done = (st.batch.done + 1).min(st.batch.total);
                    if matches!(outcome, Outcome::Failed) && job.follow {
                        st.follow_skip.insert(job.track_id.clone());
                    }
                }
            }
            // Heard as it was: now with the voice apart. (It may have been
            // heard that way already, from the audio kept.)
            if quick_first && how.1.is_some_and(|h| store::heard_rank(h) < store::heard_rank(store::heard_now(how.0, true, false))) {
                self.add_better(&mut st, &ran_id);
            }
            if matches!(outcome, Outcome::Failed) && self.inner.deps.recognizer.crashed_too_often() {
                // Background work stops for the session; songs asked for still run.
                let before = st.queue.len();
                st.queue.retain(|j| j.now);
                let dropped = before - st.queue.len();
                st.batch.total = st.batch.total.saturating_sub(dropped);
                st.error = Some(Failure { kind: FailureKind::Transcribe, message: STOPPED.into(), track_id: None });
            }
            how
        };
        // Done again or not, a song isn't queued again and again: the try
        // is noted (one that failed with the voice off is tried again in a
        // later session). How its words were heard hasn't changed. With the
        // model gone meanwhile it wasn't a try, nor when someone asked for it
        // and it couldn't be read.
        if job.redo && ended && (heard.is_some() || !job.now) && self.inner.deps.models.installed(kind).is_some() {
            let id = job.track_id.clone();
            let best = heard.unwrap_or_else(|| self.best_now(kind));
            if let Err(e) = self.inner.deps.db.write_async(move |c| store::set_tried(c, &id, model_name(kind), best)).await {
                tracing::warn!("a song done again wasn't noted: {e}");
            }
        }
        self.emit(true);
    }

    /// Waits out the pause conditions for work nobody is waiting on: the
    /// computer being busy, and battery power for the background batch.
    /// Gives way to a song someone asks for meanwhile.
    /// `batch`: work a paired Bridge may take over (it waits while it does).
    async fn wait_conditions(&self, cancel: &Stop, battery: bool, batch: bool) -> Waited {
        let pacer = &self.inner.deps.pacer;
        loop {
            if cancel.is_set() {
                return Waited::Cancelled;
            }
            let held_back = batch && self.deferring();
            let asked_for = {
                let st = self.inner.st.lock();
                st.user_paused
                    || st.current.as_ref().is_some_and(|r| r.hurry)
                    || st.queue.front().is_some_and(|j| j.now)
                    || held_back && st.queue.iter().any(|j| !j.batch)
                    // The night's work, waiting for its hours, never holds
                    // up a song that's coming up next.
                    || battery && st.queue.iter().any(|j| !j.background)
            };
            if asked_for {
                self.inner.st.lock().paused = None;
                return Waited::GiveWay;
            }
            let mut reason = if batch && self.deferring() {
                Some(PauseReason::Bridge)
            } else if battery {
                self.inner.deps.conditions.pause_reason().await
            } else {
                None
            };
            let load = pacer.load();
            if reason.is_none() && load == pace::Load::Busy {
                reason = Some(PauseReason::Busy);
            }
            // Not enough readings yet: wait a moment without saying paused.
            let settling = reason.is_none() && load == pace::Load::Unknown;
            let changed = {
                let mut st = self.inner.st.lock();
                let changed = st.paused != reason;
                st.paused = reason;
                changed
            };
            if changed {
                self.emit(true);
            }
            if reason.is_none() && !settling {
                return Waited::Go;
            }
            let poll = if settling { pacer.timing().sample } else { pacer.timing().poll };
            tokio::select! {
                _ = tokio::time::sleep(poll) => {}
                _ = self.inner.wake.notified() => {}
            }
        }
    }

    /// One song. A background song stops (and goes back at the front of the
    /// background songs, its audio kept) when someone asks for a song or a
    /// lyrics check needs the speech helper, or when someone is back at the
    /// computer while it runs with the extra threads. It stops at the speech
    /// library's next abort check and the helper, model loaded, goes on with
    /// what came first.
    async fn work(&self, job: &Job, cancel: &Stop) -> Outcome {
        let stop = Stop::new();
        let again = Arc::new(AtomicBool::new(false));
        let boosted = Arc::new(AtomicBool::new(false));
        let watch = {
            // Done with the voice apart when someone starts waiting on it:
            // its first words can come sooner.
            let quick = !job.now && !job.redo && !job.follow && self.setup().voice == VoiceOn::Processor && self.voice_model().is_some();
            // Better words for a song that has some: the next song's first ones go before.
            let better = !job.now && job.redo && job.follow;
            let (me, cancel, stop, again, boosted, now) =
                (self.clone(), cancel.clone(), stop.clone(), again.clone(), boosted.clone(), job.now);
            tokio::spawn(async move {
                loop {
                    if cancel.is_now() {
                        stop.now();
                    } else if cancel.is_set() {
                        stop.give_way();
                    }
                    let asked_for = !now && {
                        let st = me.inner.st.lock();
                        st.user_paused || st.queue.front().is_some_and(|j| j.now) || st.current.as_ref().is_some_and(|r| r.job.percent < NEARLY_DONE && (quick && r.hurry || better && st.next_waits()))
                    } || !now && me.inner.deps.recognizer.wanted();
                    me.set_waiting(me.inner.deps.songs.yielding());
                    let back = boosted.load(Ordering::Relaxed) && !me.inner.deps.pacer.away();
                    if (asked_for || back) && !stop.is_set() {
                        if back {
                            tracing::info!("someone is back at the computer: starting the song again with fewer threads");
                        } else {
                            tracing::debug!("a background song gives way");
                        }
                        again.store(true, Ordering::Relaxed);
                        stop.give_way();
                    }
                    me.tick();
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
        };
        let out = self.run_job(job, &stop, &boosted).await;
        watch.abort();
        match out {
            Outcome::Cancelled if again.load(Ordering::Relaxed) && !cancel.is_set() => Outcome::Again,
            // Cancelled while it was giving way (skipped past before the
            // watch saw it): it doesn't go back in the queue.
            Outcome::Again if cancel.is_set() => Outcome::Cancelled,
            o => o,
        }
    }

    async fn run_job(&self, job: &Job, cancel: &Stop, boosted: &AtomicBool) -> Outcome {
        let d = &self.inner.deps;
        let id = job.track_id.clone();
        // Already done (an earlier run or another trigger).
        let done_before = {
            let id = id.clone();
            d.db.read_async(move |c| store::done(c, &id)).await.unwrap_or(false)
        };
        if done_before && !job.redo {
            return Outcome::Skipped;
        }
        // Transcribed on another of the user's devices for this file (a
        // song done again is heard here: what's shared is the old one).
        if !job.redo
            && let Some(s) = self.shared()
            && let Some(found) = s.take(&id).await
        {
            d.events.done(&id, found);
            return Outcome::Skipped;
        }
        // The model: wait for a download in progress.
        let path = loop {
            if cancel.is_set() {
                return Outcome::Cancelled;
            }
            let (kind, downloading) = {
                let st = self.inner.st.lock();
                (self.model(&st), st.download.is_some())
            };
            if let Some(p) = d.models.installed(kind) {
                break (p, kind);
            }
            // While the chosen model downloads, an installed one carries on.
            if downloading
                && !job.redo
                && let Some(other) = [ModelKind::Turbo, ModelKind::Medium, ModelKind::Small]
                    .into_iter()
                    .filter(|k| *k != kind)
                    .find_map(|k| d.models.installed(k).map(|p| (p, k)))
            {
                break other;
            }
            if !downloading {
                // A failed download already said why; keep that message.
                let said = self.inner.st.lock().error.as_ref().is_some_and(|e| e.kind != FailureKind::Transcribe);
                if !said {
                    self.fail(&id, "Download the transcription model in Settings first.");
                }
                return Outcome::Failed;
            }
            self.set_stage(Stage::WaitingForModel, 0);
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                _ = self.inner.wake.notified() => {}
            }
        };
        let (model_path, kind) = path;
        // A file from before checks were noted is checked once, off the
        // async threads; a bad one is removed and downloaded again.
        if d.models.needs_verify(kind) {
            let m = d.models.clone();
            if !tokio::task::spawn_blocking(move || m.verify(kind)).await.unwrap_or(false) {
                self.fail(&id, "The transcription model was damaged, so Platter removed it. Download it again in Settings.");
                return Outcome::Failed;
            }
        }
        if let Some(r) = self.inner.st.lock().current.as_mut() {
            r.job.model = kind;
        }
        if !job.now {
            // A song done again with the voice alone isn't the Bridge's to do.
            let bridge_may = job.batch && !(job.redo && self.voice_model().is_some());
            match self.wait_conditions(cancel, job.background, bridge_may).await {
                Waited::Go => {}
                Waited::Cancelled => return Outcome::Cancelled,
                Waited::GiveWay => return Outcome::Again,
            }
        }
        if job.better_only && self.setup().voice == VoiceOn::Processor && self.voice_model().is_none() {
            // Queued for its voice, which can't be had now: hearing it the
            // way it was heard before gives nothing new. It stays due.
            let id = id.clone();
            let was = d.db.read_async(move |c| store::heard(c, &id)).await.ok().flatten();
            if was.is_some_and(|h| store::heard_rank(h) >= store::heard_rank(store::heard_now(kind, false, false))) {
                return Outcome::Skipped;
            }
        }
        if job.check_other && d.other.has_lyrics(&id).await {
            return Outcome::Skipped;
        }
        // Official synced lyrics that match the recording win: no transcription.
        if d.other.official_synced(&id).await == Official::Matched {
            tracing::info!("official synced lyrics match the song: not transcribed");
            let (id, now) = (id.clone(), now_s());
            let _ = d.db.write_async(move |c| store::official_checked(c, &id, now)).await;
            return Outcome::Skipped;
        }
        if cancel.is_set() {
            return Outcome::Cancelled;
        }
        let held = {
            let mut st = self.inner.st.lock();
            if st.held.as_ref().is_some_and(|h| h.0 == id) { st.held.take().map(|h| h.1) } else { None }
        };
        // Kept from a quick hearing, but the voice can be had apart now: read again.
        let wants_voice = !self.quick_first(job) && self.setup().voice == VoiceOn::Processor && self.voice_model().is_some();
        let held = held.filter(|h| match h {
            Held::Heard(h) => h.voiced || h.best || !wants_voice,
            Held::Song(_) => true,
        });
        let song = match held {
            Some(Held::Heard(h)) => match h.mix.clone().filter(|_| self.quick_first(job)) {
                // The voice waits for the second time round.
                Some(mix) => {
                    self.inner.st.lock().held = Some((id.clone(), Held::Heard(h)));
                    Ok(Heard { pcm: mix, voiced: false, best: false, mix: None })
                }
                None => Ok(h),
            },
            Some(Held::Song(d)) => self.hear(job, d, cancel).await,
            None => match self.read_song(job, cancel).await {
                Ok(d) => self.hear(job, d, cancel).await,
                Err(o) => Err(o),
            },
        };
        let heard_as = match song {
            Ok(h) => h,
            Err(o) => return o,
        };
        let pcm = heard_as.pcm.clone();
        let second = heard_as.best.then(|| self.second_model()).flatten();
        // Heard for the second time or not, it's as good as it gets here.
        let heard = store::heard_now(kind, heard_as.best, second.is_some());
        if let Some(r) = self.inner.st.lock().current.as_mut() {
            r.heard = Some(heard);
        }
        self.set_stage(Stage::Transcribing, 0);
        // More threads because nobody's at the computer: back to fewer the
        // moment someone is (the song starts again). On the graphics card
        // the processor only feeds it: one or two threads.
        let on_gpu = d.gpu.active().is_some();
        let (threads, boost) = if on_gpu { (d.pacer.gpu_threads(), false) } else { self.threads(job) };
        boosted.store(boost, Ordering::Relaxed);
        let started = Instant::now();
        let seconds = pcm.len() / audio::RATE as usize;
        let hints = {
            let id = id.clone();
            let song = d.db.read_async(move |c| store::title_artist(c, &id)).await.unwrap_or_else(|e| {
                tracing::warn!("the song's title wasn't readable for the transcription: {e}");
                None
            });
            self.setup().hints(kind, song.as_ref().map(|s| s.0.as_str()), song.as_ref().and_then(|s| s.1.as_deref()))
        };
        let (segments, how) = match self.listen(&id, &model_path, kind, &heard_as, threads, hints, second.as_deref(), cancel).await {
            Ok(s) => s,
            Err(o) => {
                // Stopped for a song asked for: keep the audio for later.
                if matches!(o, Outcome::Cancelled) && !job.now {
                    let mut st = self.inner.st.lock();
                    // The voice kept for the second time round is worth more.
                    if !st.held.as_ref().is_some_and(|h| h.0 == id && matches!(&h.1, Held::Heard(k) if k.voiced)) {
                        st.held = Some((id.clone(), Held::Heard(heard_as)));
                    }
                }
                return o;
            }
        };
        // The second listener let it down: saved as what it is.
        let heard = if how == Second::Fine { heard } else { store::heard_now(kind, heard_as.best, false) };
        if let Some(r) = self.inner.st.lock().current.as_mut() {
            r.heard = Some(heard);
        }
        let outcome = self.finish_song(job, kind, segments, seconds, started, threads, heard, cancel).await;
        // It failed on a song done again for its words: that song had its
        // chance, else it would come first every time and keep the others
        // from theirs.
        if how == Second::Failed && job.redo && job.batch && matches!(outcome, Outcome::Done) {
            let best = store::heard_now(kind, heard_as.best, true);
            if let Err(e) = d.db.write_async(move |c| store::set_tried(c, &id, model_name(kind), best)).await {
                tracing::warn!("a song the second listener failed on wasn't noted: {e}");
            }
        }
        outcome
    }

    /// The song's words. With the voice apart, both the voice and the whole
    /// mix are heard in pieces cut where the voice is quietest, and each
    /// piece keeps the better hearing. The mix alone is heard the way that
    /// suits the model ([`ModelKind::mix_in_pieces`]). Lines found where the voice was quiet
    /// and unsure ones are left out. With a `second` listener's model, the
    /// words are its own in the end, when that works out.
    #[allow(clippy::too_many_arguments)]
    async fn listen(
        &self,
        id: &str,
        model_path: &std::path::Path,
        kind: ModelKind,
        heard: &Heard,
        threads: usize,
        mut hints: engine::Hints,
        second: Option<&std::path::Path>,
        cancel: &Stop,
    ) -> Result<(Vec<lines::Segment>, Second), Outcome> {
        if heard.voiced || kind.mix_in_pieces() {
            hints.pieces = pieces::cut(&heard.pcm);
            hints.words_only = true;
            hints.prompt.clear();
        }
        let Some(mix) = heard.mix.as_ref().filter(|_| heard.voiced) else {
            let all = self.recognize(id, model_path, kind, &heard.pcm, threads, &hints, cancel, (0, 100)).await?;
            return Ok((lines::keep_sure(all, &hints.prompt), Second::Fine));
        };
        let end = if second.is_some() { SECOND_FROM } else { 100 };
        let half = VOICE_SHARE + (end - VOICE_SHARE) / 2;
        let voice = self.recognize(id, model_path, kind, &heard.pcm, threads, &hints, cancel, (VOICE_SHARE, half)).await?;
        let whole = self.recognize(id, model_path, kind, mix, threads, &hints, cancel, (half, end)).await?;
        let first = pieces::both(&hints.pieces, &heard.pcm, voice, whole, &hints.prompt);
        let Some(model) = second.filter(|_| !first.is_empty()) else { return Ok((first, Second::Fine)) };
        match self.second_words(model, mix, &hints.pieces, threads, cancel).await {
            Ok(told) => {
                let quiet = quiet::spans(&heard.pcm);
                Ok((quiet::drop_made_up(second::agree(&hints.pieces, first, &told), &quiet), Second::Fine))
            }
            Err(second::SecondError::Cancelled) => Err(Outcome::Cancelled),
            // Switched off meanwhile, and its model with it (it may be on
            // again by now): not its fault.
            Err(second::SecondError::Failed(_)) if self.inner.st.lock().second_off || !model.is_file() => Ok((first, Second::NoRoom)),
            Err(second::SecondError::Failed(m)) => {
                tracing::warn!("the second listener didn't work, the first one's words are used: {m}");
                self.second_went_wrong();
                Ok((first, Second::Failed))
            }
            Err(second::SecondError::NoRoom) => {
                tracing::info!("not enough memory free for the second listener, the first one's words are used");
                self.second_went_wrong();
                Ok((first, Second::NoRoom))
            }
        }
    }

    /// Each piece's words from the second listener.
    async fn second_words(
        &self,
        model: &std::path::Path,
        mix: &Arc<Vec<f32>>,
        pieces: &[(u32, u32)],
        threads: usize,
        cancel: &Stop,
    ) -> Result<Vec<second::Told>, second::SecondError> {
        let d = &self.inner.deps;
        let Some(ear) = d.second.as_ref().map(|s| s.ear.clone()) else { return Err(second::SecondError::Failed("there isn't one".into())) };
        // Its model is big: the first one makes room.
        d.recognizer.unload();
        let gpu = d.gpu.active().is_some();
        let (model, mix, pieces, cancel, me) = (model.to_path_buf(), mix.clone(), pieces.to_vec(), cancel.clone(), self.clone());
        let started = Instant::now();
        let res = tokio::task::spawn_blocking(move || {
            let ask = second::Ask { model: &model, pcm: &mix, pieces: &pieces, threads, gpu };
            ear.hear(&ask, &cancel, &|n| me.set_stage(Stage::Transcribing, SECOND_FROM + ((100 - SECOND_FROM) as usize * n / pieces.len().max(1)) as u8))
        })
        .await
        .unwrap_or_else(|e| Err(second::SecondError::Failed(e.to_string())));
        if res.is_ok() {
            tracing::info!(took_ms = started.elapsed().as_millis() as u64, "the second listener is done");
        }
        res
    }

    /// Whether the second listener is used where there is one. Off, its
    /// model goes: it's big, and comes back by itself.
    pub fn set_second(&self, on: bool) {
        let was_off = std::mem::replace(&mut self.inner.st.lock().second_off, !on);
        if !on {
            self.inner.second.stop.store(true, Ordering::SeqCst);
            if !was_off {
                self.drop_better();
                self.inner.wake.notify_one();
                self.emit(true);
            }
            // Both sizes: which one it is here isn't known until the
            // graphics card is.
            for size in [second::Size::Full, second::Size::Compact] {
                if let Some(s) = &self.inner.deps.second
                    && s.models.installed(size).is_some()
                    && let Err(e) = s.models.delete(size)
                {
                    // In use for a song: it goes when Platter next starts.
                    tracing::info!("the second listener's model is still there: {e}");
                }
            }
        } else if was_off {
            // Turned on again, it gets another chance.
            *self.inner.second.off.lock() = None;
            self.inner.wake.notify_one();
        }
    }

    /// Songs are done without the second listener for now, and the ones
    /// queued only for its words wait too: they stay due.
    fn second_went_wrong(&self) {
        *self.inner.second.off.lock() = Some(Instant::now());
        self.drop_better();
    }

    /// Takes the songs queued only to be done better out again.
    fn drop_better(&self) {
        let mut st = self.inner.st.lock();
        let before = st.queue.len();
        st.queue.retain(|j| !(j.redo && j.batch && j.better_only));
        let dropped = before - st.queue.len();
        st.batch.total = st.batch.total.saturating_sub(dropped);
    }

    /// The words the speech model hears in `pcm`. `share` is the part of the
    /// song's percent this takes. A cancel is [`Outcome::Cancelled`] (the
    /// caller keeps the audio); other trouble is said and failed.
    #[allow(clippy::too_many_arguments)]
    async fn recognize(
        &self,
        id: &str,
        model_path: &std::path::Path,
        kind: ModelKind,
        pcm: &Arc<Vec<f32>>,
        threads: usize,
        hints: &engine::Hints,
        cancel: &Stop,
        share: (u8, u8),
    ) -> Result<Vec<lines::Segment>, Outcome> {
        let d = &self.inner.deps;
        let started = Instant::now();
        let res = {
            let rec = d.recognizer.clone();
            let (cancel, pcm, hints, model_path) = (cancel.clone(), pcm.clone(), hints.clone(), model_path.to_path_buf());
            let progress = self.helper_steps(share.0, share.1);
            tokio::task::spawn_blocking(move || rec.transcribe(&model_path, kind, &pcm, threads, &hints, cancel, progress)).await
        };
        match res {
            Ok(Ok(s)) => {
                // Heard twice (voice and mix), each hearing is half the song's work.
                let audio_s = pcm.len() as f64 / audio::RATE as f64 / if share == (0, 100) { 1.0 } else { 2.0 };
                d.speeds.record(kind, d.gpu.active().is_some(), audio_s, started.elapsed());
                Ok(s)
            }
            Ok(Err(RecognizeError::Cancelled)) => Err(Outcome::Cancelled),
            Ok(Err(RecognizeError::Crashed)) => {
                self.fail(id, "The speech model stopped unexpectedly on this song.");
                Err(Outcome::Failed)
            }
            Ok(Err(RecognizeError::Failed(m))) => {
                tracing::warn!("transcription failed: {m}");
                self.fail(id, "Transcription failed for this song.");
                Err(Outcome::Failed)
            }
            Err(e) => {
                tracing::warn!("transcription task failed: {e}");
                self.fail(id, "Transcription failed for this song.");
                Err(Outcome::Failed)
            }
        }
    }

    /// Until someone waits on the song being done.
    async fn wait_hurry(&self) {
        while !self.inner.st.lock().current.as_ref().is_some_and(|r| r.hurry) {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// Reads and decodes a song (in stereo too when its voice will be separated).
    async fn read_song(&self, job: &Job, cancel: &Stop) -> Result<audio::Decoded, Outcome> {
        let d = &self.inner.deps;
        let id = job.track_id.clone();
        self.set_stage(Stage::Reading, 0);
        let song = match d.songs.read(&id, cancel.flag()).await {
            Ok(s) => s,
            Err(AudioError::Cancelled) => return Err(Outcome::Cancelled),
            Err(AudioError::Unreachable(m)) => {
                tracing::info!("transcription can't read the song now: {m}");
                if job.background {
                    self.inner.st.lock().paused = Some(PauseReason::Offline);
                    self.emit(true);
                    tokio::select! {
                        _ = tokio::time::sleep(OFFLINE_RETRY) => {}
                        _ = wait_flag(cancel.flag()) => {}
                        _ = self.wait_hurry() => {}
                    }
                    self.inner.st.lock().paused = None;
                    return Err(if cancel.is_set() { Outcome::Cancelled } else { Outcome::Retry });
                }
                self.fail(&id, "Couldn't read this song from your server. Try again when it's connected.");
                return Err(Outcome::Failed);
            }
            Err(AudioError::Unreadable(m)) => {
                tracing::info!("transcription can't use this file: {m}");
                self.fail(&id, "This song's file couldn't be read for transcription.");
                return Err(Outcome::Failed);
            }
        };
        self.set_stage(Stage::Decoding, 0);
        let pcm = {
            let cancel = cancel.flag().clone();
            let SongAudio { bytes, hint, .. } = song;
            let stereo = self.voice_model().filter(|_| !self.quick_first(job)).map(|_| (voice::RATE, voice::MAX_SECONDS));
            tokio::task::spawn_blocking(move || audio::decode(bytes, hint.as_deref(), &cancel, stereo)).await
        };
        match pcm {
            Ok(Ok(p)) => Ok(p),
            Ok(Err(AudioError::Cancelled)) => Err(Outcome::Cancelled),
            Ok(Err(e)) => {
                tracing::info!("transcription decode failed: {e:?}");
                self.fail(&id, "This song's file couldn't be decoded for transcription.");
                Err(Outcome::Failed)
            }
            Err(e) => {
                tracing::warn!("decode task failed: {e}");
                self.fail(&id, "Transcription failed.");
                Err(Outcome::Failed)
            }
        }
    }

    /// What the speech model hears: the song's voice when it was decoded
    /// for that and can still be separated, else its whole mix. Trouble
    /// separating means the mix (and the rest of the session skips it); a
    /// cancel keeps the decoded song for later.
    async fn hear(&self, job: &Job, song: audio::Decoded, cancel: &Stop) -> Result<Heard, Outcome> {
        if self.quick_first(job) {
            return Ok(Heard { pcm: Arc::new(song.speech), voiced: false, best: false, mix: None });
        }
        let sep = self.inner.deps.voice.as_ref().map(|v| v.separator.clone());
        let threads = (self.setup().voice == VoiceOn::Processor).then(|| self.threads(job).0);
        let (Some(sep), Some(weights), true) = (sep, self.voice_model(), song.stereo.is_some()) else {
            // Too long to separate is as good as it gets. Read before the
            // voice could be had, it's worth hearing again later.
            let best = song.stereo_asked && self.voice_model().is_some();
            return Ok(Heard { pcm: Arc::new(song.speech), voiced: false, best, mix: None });
        };
        // Kept for a second try when the voice alone gives few words.
        let mix = Arc::new(song.speech.clone());
        self.set_stage(Stage::Transcribing, 0);
        let progress = self.helper_steps(0, VOICE_SHARE);
        let stop = cancel.clone();
        let res = tokio::task::spawn_blocking(move || voice::voice_or_mix(Some((&*sep, &weights)), song, threads, &stop, progress)).await;
        match res {
            Ok(Ok((mut pcm, heard))) => {
                if heard == voice::Heard::MixAfterTrouble {
                    *self.inner.voice.off.lock() = Some(Instant::now());
                    if job.better_only && self.setup().voice == VoiceOn::Processor {
                        // It keeps the words it has. At night it's noted as
                        // tried: else it would come first again and turn the
                        // voice off for every other song each time.
                        if job.batch {
                            let mut st = self.inner.st.lock();
                            let twice = self.setup().second.is_some() && !st.second_off;
                            if let Some(r) = st.current.as_mut() {
                                r.heard = Some(store::heard_now(r.job.model, true, twice));
                            }
                        }
                        return Err(Outcome::Skipped);
                    }
                }
                let voiced = heard == voice::Heard::Voice;
                if voiced {
                    let q = quiet::spans(&pcm);
                    quiet::hush(&mut pcm, &q);
                }
                Ok(Heard { pcm: Arc::new(pcm), voiced, best: heard != voice::Heard::MixAfterTrouble, mix: voiced.then_some(mix) })
            }
            Ok(Err(song)) => {
                if !job.now {
                    self.inner.st.lock().held = Some((job.track_id.clone(), Held::Song(song)));
                }
                Err(Outcome::Cancelled)
            }
            Err(e) => {
                tracing::warn!("voice task failed: {e}");
                *self.inner.voice.off.lock() = Some(Instant::now());
                self.fail(&job.track_id, "Transcription failed.");
                Err(Outcome::Failed)
            }
        }
    }

    /// Lines from the words, saved.
    #[allow(clippy::too_many_arguments)]
    async fn finish_song(
        &self,
        job: &Job,
        kind: ModelKind,
        segments: Vec<lines::Segment>,
        seconds: usize,
        started: Instant,
        threads: usize,
        heard: i64,
        cancel: &Stop,
    ) -> Outcome {
        let d = &self.inner.deps;
        let id = job.track_id.clone();
        if cancel.is_set() {
            return Outcome::Cancelled;
        }
        let found_lines = lines::to_lines(&segments);
        let body = lines::to_lrc(&found_lines);
        tracing::info!(
            seconds,
            took_ms = started.elapsed().as_millis() as u64,
            threads,
            lines = found_lines.len(),
            model = model_name(kind),
            gpu = self.inner.deps.gpu.active().is_some(),
            "song transcribed"
        );
        // Done again and nothing came out, or not as good as what it has:
        // the words it has stay, here and on the user's other devices (the
        // try is noted, see `process`).
        if job.redo {
            let (id2, empty, better_only) = (id.clone(), found_lines.is_empty(), job.better_only);
            let keep = d.db.read_async(move |c| {
                let was = store::heard(c, &id2)?.unwrap_or(store::HEARD_OLD);
                let worse = |m: &str| better_only && store::quality(m, was) > store::quality(model_name(kind), heard);
                Ok(match user::get(c, &id2)?.filter(|o| !o.text.trim().is_empty()) {
                    Some(own) => empty || own.auto.is_some_and(|m| worse(&m)),
                    // No words is a result too.
                    None => store::empty_model(c, &id2)?.is_some_and(|(m, _)| worse(&m)),
                })
            });
            if keep.await.unwrap_or(true) {
                tracing::info!("not better this time: the song keeps the words it has");
                self.inner.st.lock().other_model.retain(|(t, _)| *t != id);
                return Outcome::Skipped;
            }
        }
        let saved = {
            let (id, body, model, now) = (id.clone(), body.clone(), model_name(kind), now_s());
            d.db.write_async(move |c| {
                let saved = store::save(c, &id, &body, model, now)?;
                store::set_heard(c, &id, heard)?;
                Ok(saved)
            })
            .await
        };
        match saved {
            // Kept behind the user's own lyrics: here and on their other devices.
            Ok(false) => {
                if let Some(s) = self.shared() {
                    s.saved(&id, &body, model_name(kind)).await;
                }
                d.events.done(&id, true);
            }
            Ok(true) => {
                {
                    let mut st = self.inner.st.lock();
                    let chosen = self.model(&st);
                    st.other_model.retain(|(t, _)| *t != id);
                    if kind != chosen {
                        st.other_model.push((id.clone(), kind));
                    }
                }
                // Official lyrics were looked for just before.
                let (id2, now) = (id.clone(), now_s());
                let _ = d.db.write_async(move |c| store::official_checked(c, &id2, now)).await;
                if let Some(s) = self.shared() {
                    s.saved(&id, &body, model_name(kind)).await;
                }
                d.events.done(&id, !found_lines.is_empty())
            }
            Err(e) => {
                tracing::warn!("transcription not saved: {e}");
                self.fail(&id, "The transcription couldn't be saved.");
                return Outcome::Failed;
            }
        }
        Outcome::Done
    }
}

enum Outcome {
    Done,
    Skipped,
    Failed,
    Cancelled,
    /// Put back at the end of the queue (the server was unreachable).
    Retry,
    /// Put back after the songs someone is waiting on (it gave way to one,
    /// or starts again with fewer threads).
    Again,
}

enum Waited {
    Go,
    Cancelled,
    /// A song someone is waiting on came first.
    GiveWay,
}

async fn wait_flag(flag: &AtomicBool) {
    while !flag.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}
