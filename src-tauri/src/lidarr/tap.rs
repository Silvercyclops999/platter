//! Tap a song the library doesn't have, and it plays.
//!
//! A tap sends a quick request ([`Speed::Quick`]: only the album goes into
//! Lidarr, and the fastest good release is grabbed at once), then follows
//! the download every couple of seconds. As soon as the song's file is
//! complete and this device can open it, it plays from the download; when
//! Lidarr has imported it, Plex is asked to scan just that folder, and once
//! the library has the song, playback moves to Plex's copy at the same spot.
//! Without the file nearby it plays the moment the library has it.
//!
//! Every guard of a request stays: the same MusicBrainz checks, the whole
//! setup check before and after the writes, one search of the indexers per
//! tap, and a second tap on the same song while it's coming joins the
//! first. The app plays and shows it through [`TapHost`].

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use super::Lidarr;
use super::paths::NormPath;
use super::recover;
use super::request::{GetNeeds, RequestInput, RequestRecord, Speed};
use super::status::{RequestState, map_status};
use crate::db::store::{kv_get, kv_set};
use crate::error::{AppError, AppResult};

/// How often a tap in flight is followed.
pub const TAP_EVERY: Duration = Duration::from_secs(2);
/// A download that hasn't moved for this long is said to have stalled.
pub const STALLED_AFTER: Duration = Duration::from_secs(120);
/// How long after the import Plex may take to show the song before it's
/// flagged (the download's copy keeps playing meanwhile).
pub const PLEX_WAIT: Duration = Duration::from_secs(10 * 60);
/// Once flagged, a tap is looked at this often (Plex may still show it).
pub const LATE_EVERY: Duration = Duration::from_secs(60);
/// How long after the import a tap is followed at all; then it stops, and
/// Library doctor keeps listing the song.
pub const PLEX_GIVE_UP: Duration = Duration::from_secs(60 * 60);
/// A request still waiting to reach Lidarr is sent again at most this often
/// while a tap waits on it.
pub const TAP_RETRY_EVERY: Duration = Duration::from_secs(30);
/// A tap nothing has turned up for is looked at this often (the search again
/// is on the request's own schedule).
pub const WAITING_EVERY: Duration = Duration::from_secs(60);
/// A song that lands this long after its tap doesn't start by itself any
/// more: whoever tapped it is doing something else by now.
pub const PLAYS_WITHIN: Duration = Duration::from_secs(15 * 60);
/// With nothing grabbed this long after the tap, it says it's still looking.
pub const STILL_LOOKING_AFTER: Duration = Duration::from_secs(3 * 60);
/// While a download went wrong, the request is brought up to date at most
/// this often.
const CATCH_UP_EVERY: Duration = Duration::from_secs(10);
/// Taps kept in the list (the newest).
const KEEP_TAPS: usize = 20;
const LAST_GET_KEY: &str = "lidarr.lastGet";

pub const STALLED_NOTE: &str = "The download has stalled. Platter keeps waiting and plays it as soon as it's here.";
pub const AWAY_NOTE: &str = "Platter can't reach Lidarr from here right now. It keeps trying.";
pub const PLEX_LATE_NOTE: &str = "Plex hasn't shown this song yet, so it's playing from the download. Library doctor lists it.";
pub const PLEX_GAVE_UP_NOTE: &str = "Plex still hasn't shown this song. Library doctor lists it.";

/// What the user sees in place of the seek bar while a tapped song comes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TapPhase {
    /// Asking the indexers.
    Searching,
    Downloading,
    /// Nothing usable on the indexers yet: it stays on the list and is
    /// searched again on the usual schedule.
    Waiting,
    /// Downloaded; Lidarr is moving it into the library.
    Importing,
    /// Playing (from the download or the library).
    Playing,
    /// In the library (a tap that wasn't the latest, or played already).
    Ready,
    Failed,
}

impl TapPhase {
    /// Still followed.
    pub fn live(self) -> bool {
        !matches!(self, TapPhase::Ready | TapPhase::Failed)
    }
}

/// When each step was reached, in ms after the tap.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TapTimings {
    /// The release was grabbed.
    pub found_ms: Option<u64>,
    /// The file was complete.
    pub downloaded_ms: Option<u64>,
    /// The song started.
    pub playing_ms: Option<u64>,
    /// The library had it.
    pub in_library_ms: Option<u64>,
}

/// A library track for a tapped song.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryTrack {
    pub track_id: String,
    pub album_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Tap {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub release_group_id: String,
    pub thumb: Option<String>,
    pub duration_ms: Option<u64>,
    pub phase: TapPhase,
    pub progress: Option<u8>,
    /// Why it's waiting, stalled or failed, in plain words.
    pub message: Option<String>,
    pub request_id: String,
    pub timings: TapTimings,
    /// The latest tap: the one that plays when it lands.
    pub wanted: bool,
    /// Playing from the finished download (until the library has it).
    pub from_download: bool,
    /// The download Lidarr wants added by hand ([`RequestRecord::blocked`]).
    pub blocked: Option<String>,
    #[serde(skip)]
    pub file: Option<PathBuf>,
    #[serde(skip)]
    pub track: Option<LibraryTrack>,
    #[serde(skip)]
    started: Option<tokio::time::Instant>,
    #[serde(skip)]
    scanned: bool,
    #[serde(skip)]
    imported_at: Option<tokio::time::Instant>,
    #[serde(skip)]
    moved_at: Option<tokio::time::Instant>,
    #[serde(skip)]
    flagged: bool,
    #[serde(skip)]
    looked_at: Option<tokio::time::Instant>,
    /// Stopped following: Plex never showed it.
    #[serde(skip)]
    gave_up: bool,
    /// When a download gone wrong last had the request brought up to date.
    #[serde(skip)]
    caught_up_at: Option<tokio::time::Instant>,
}

impl Tap {
    fn since(&self) -> Option<u64> {
        self.started.map(|s| s.elapsed().as_millis() as u64)
    }
}

/// What the app sends for a tap.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TapInput {
    pub title: String,
    pub artist: String,
    #[serde(default)]
    pub artist_id: Option<String>,
    #[serde(default)]
    pub artist_mbid: Option<String>,
    /// The album it's on (the catalogue's official one), when known.
    #[serde(default)]
    pub album: Option<String>,
    #[serde(default)]
    pub release_group_id: Option<String>,
    #[serde(default)]
    pub isrc: Option<String>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub thumb: Option<String>,
    /// The album's name typed, for the very first request ever.
    #[serde(default)]
    pub typed: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TapOutcome {
    pub tap: Option<Tap>,
    pub needs: Option<GetNeeds>,
}

/// The last get's timings, for Settings > Lidarr.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LastGet {
    pub title: String,
    pub at: i64,
    pub timings: TapTimings,
}

/// The app's side: showing taps and playing them.
#[async_trait]
pub trait TapHost: Send + Sync {
    /// A tap changed (for Now playing's "Getting it" line).
    fn changed(&self, tap: &Tap);
    /// Play the finished download now (the wanted tap).
    async fn play_file(&self, tap: &Tap, file: &Path) -> AppResult<()>;
    /// The library has it: play it, or move playback from the download to
    /// it at the same spot when the download is still playing. Returns
    /// whether it played.
    async fn play_library(&self, tap: &Tap, track: &LibraryTrack, from_download: bool) -> AppResult<bool>;
    /// Ask the library to catch up with the server.
    fn refresh_library(&self);
    /// Plex never showed it (for Library doctor).
    fn flag_missing(&self, _tap: &Tap) {}
    /// The library has a song that was flagged.
    fn found(&self, _tap: &Tap) {}
}

/// Taps on this device, followed until they play.
#[derive(Clone)]
pub struct Taps {
    lidarr: Lidarr,
    host: Arc<dyn TapHost>,
    list: Arc<Mutex<Vec<Tap>>>,
    /// One follow at a time.
    following: Arc<tokio::sync::Mutex<()>>,
    /// Where a tap goes when this device isn't the server owner's: a
    /// request to the owner.
    requests: Arc<Mutex<Option<crate::asks::Asks>>>,
    /// When a waiting request was last sent again for a tap.
    retried_at: Arc<Mutex<Option<tokio::time::Instant>>>,
}

/// What a tap says when it became a request to the server's owner.
pub const REQUESTED_NOTE: &str = "Requested. You'll hear when it's here.";

/// Folded for comparing names: letters and digits, lower case.
pub fn fold(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

const AUDIO: &[&str] = &["flac", "mp3", "m4a", "aac", "ogg", "opus", "wav", "aiff", "aif", "alac", "wv", "ape", "dsf"];

fn is_audio(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| AUDIO.contains(&e.to_ascii_lowercase().as_str()))
}

fn audio_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() && depth > 0 {
            audio_files(&p, depth - 1, out);
        } else if p.is_file() && is_audio(&p) {
            out.push(p);
        }
    }
}

/// The song's file in a finished download: the file itself, the only audio
/// file in the folder, or the one whose name (else title tag) is the song's.
pub fn find_song(at: &Path, title: &str) -> Option<PathBuf> {
    if at.is_file() {
        return is_audio(at).then(|| at.to_path_buf());
    }
    let mut files = Vec::new();
    audio_files(at, 2, &mut files);
    files.sort();
    if files.len() == 1 {
        return files.pop();
    }
    let want = fold(title);
    if want.is_empty() {
        return None;
    }
    let raw = |p: &PathBuf| p.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_string();
    // The name as it is, then with its track number off ("01 - Dawn",
    // "1-02 Dawn"), so a title that is a number ("1999") still matches.
    let exact = files.iter().find(|p| {
        let r = raw(p);
        let once = without_number(&r);
        let digits_off = fold(&r).trim_start_matches(|c: char| c.is_ascii_digit()).to_string();
        [fold(&r), fold(once), fold(without_number(once)), digits_off].contains(&want)
    });
    if let Some(p) = exact {
        return Some(p.clone());
    }
    let tagged = files.iter().find(|p| {
        use lofty::file::TaggedFileExt;
        use lofty::prelude::Accessor;
        lofty::read_from_path(p).ok().and_then(|f| f.primary_tag().and_then(|t| t.title().map(|s| fold(&s)))).is_some_and(|t| t == want)
    });
    // A longer name ("Dawn (Remastered)", "1999 (Live)"), never counting the track number.
    let numeric = want.chars().all(|c| c.is_ascii_digit());
    let longer = |p: &&PathBuf| {
        let r = raw(p);
        let name = without_number(&r);
        if numeric { name.split(|c: char| !c.is_ascii_digit()).next() == Some(want.as_str()) } else { fold(name).contains(&want) }
    };
    tagged.or_else(|| files.iter().find(longer)).cloned()
}

/// Whether a file is the song that was asked for, by its length: a whole CD
/// in one file, a sample, or a file that can't be read isn't. Versions of a
/// song differ, so it only has to be near. With no length to go by, anything
/// up to half an hour will do.
pub fn right_length(file: &Path, duration_ms: Option<u64>) -> bool {
    use lofty::file::AudioFile;
    let read = || lofty::probe::Probe::open(file).ok()?.guess_file_type().ok()?.read().ok();
    let Some(ms) = read().map(|f| f.properties().duration().as_millis() as u64).filter(|ms| *ms > 0) else { return false };
    match duration_ms.filter(|d| *d > 0) {
        Some(want) => ms + 15_000 >= want * 7 / 10 && ms <= want * 3 / 2 + 30_000,
        None => ms <= 30 * 60_000,
    }
}

/// A file name without its leading number: "01 - Dawn" is "Dawn". A name
/// that is only a number ("1999") or runs on from one ("2Dawn") stays. The
/// caller also compares the name as it is, for titles like "99 Problems".
fn without_number(stem: &str) -> &str {
    let s = stem.trim_start();
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    if end == 0 || end == s.len() {
        return s;
    }
    let rest = &s[end..];
    if rest.starts_with(|c: char| c.is_alphanumeric()) {
        return s;
    }
    let rest = rest.trim_start_matches(|c: char| !c.is_alphanumeric());
    if rest.is_empty() { s } else { rest }
}

/// Where this device opens a path Lidarr names: through the music share
/// mapping, or as it is when Lidarr runs here.
pub fn local_path(share: &crate::musicshare::ShareMap, lidarr_path: &str) -> Option<PathBuf> {
    if lidarr_path.trim().is_empty() {
        return None;
    }
    share.music_path(lidarr_path).filter(|p| p.exists()).or_else(|| {
        let p = PathBuf::from(lidarr_path);
        (p.is_absolute() && p.exists()).then_some(p)
    })
}

/// The library's track for a tapped song: on the album Plex matched to the
/// release group, else on the album with its name by its artist.
pub fn library_track(c: &rusqlite::Connection, rgid: &str, album: &str, artist: &str, title: &str) -> AppResult<Option<LibraryTrack>> {
    let mut ids: Vec<String> = Vec::new();
    let mut st = c.prepare_cached("SELECT id FROM albums WHERE lower(mbid) = ?1")?;
    ids.extend(st.query_map([rgid.trim().to_ascii_lowercase()], |r| r.get::<_, String>(0))?.flatten());
    if ids.is_empty() && !album.trim().is_empty() {
        let (fa, fr) = (fold(album), fold(artist));
        let mut st = c.prepare_cached("SELECT id, title, artist_title FROM albums ORDER BY added_at DESC LIMIT 2000")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
        ids.extend(rows.flatten().filter(|(_, t, a)| fold(t) == fa && fold(a) == fr).map(|(id, _, _)| id));
    }
    let want = fold(title);
    for id in ids {
        let tracks = crate::db::queries::album_tracks(c, &id)?;
        if let Some(t) = tracks.iter().find(|t| fold(&t.title) == want).or_else(|| (tracks.len() == 1).then(|| &tracks[0])) {
            return Ok(Some(LibraryTrack { track_id: t.id.clone(), album_id: id }));
        }
    }
    Ok(None)
}

/// What one look at Lidarr found for a tapped album.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Probe {
    pub state: Option<RequestState>,
    pub progress: Option<u8>,
    /// The download is complete (or being imported) at this path.
    pub finished_at: Option<String>,
    /// Imported files, as Lidarr sees them.
    pub imported: Vec<String>,
    /// The download went wrong (broken, or Lidarr couldn't import it).
    pub trouble: bool,
    /// Why the download client isn't getting anywhere, when it says so.
    pub note: Option<String>,
}

impl Lidarr {
    /// Request a song's album the quick way.
    pub async fn tap_request(&self, input: RequestInput) -> AppResult<RequestRecord> {
        self.request_with(input, Speed::Quick).await
    }

    /// Lidarr's queue, history and files for one album. Reads only.
    pub async fn probe(&self, album_id: i64, rgid: &str, rec: &RequestRecord) -> AppResult<Probe> {
        let s = self.look(album_id, rgid).await?;
        let Some(album) = s.album else {
            return Ok(Probe { state: Some(RequestState::Failed), ..Default::default() });
        };
        let history = recover::history_that_counts(rec, s.history);
        let queue = recover::queue_that_counts(rec, &s.queue);
        let state = map_status(&album, &queue, &history);
        let mine = queue.iter().find(|q| q.album_id == Some(album_id));
        let trouble = state == RequestState::Failed || mine.is_some_and(|q| q.import_failed() || q.import_blocked());
        // Only once the client says it's complete: with nothing left to
        // download it may still be unpacking.
        let done = !trouble
            && mine.is_some_and(|q| {
                let t = q.tracked_download_state.as_deref().unwrap_or_default().to_ascii_lowercase();
                q.status.eq_ignore_ascii_case("completed") || matches!(t.as_str(), "importpending" | "importing")
            });
        let note = mine.and_then(recover::client_note).map(str::to_string);
        let finished_at = mine.filter(|_| done).and_then(|q| q.output_path.clone()).filter(|p| !p.trim().is_empty());
        let imported = if state == RequestState::Imported { s.files } else { Vec::new() };
        Ok(Probe { state: Some(state), progress: super::status::progress(album_id, &queue), finished_at, imported, trouble, note })
    }

    /// The last get's timings.
    pub fn last_get(&self) -> Option<LastGet> {
        self.inner.db.read(|c| kv_get(c, LAST_GET_KEY)).ok().flatten().and_then(|s| serde_json::from_str(&s).ok())
    }

    fn save_last_get(&self, g: &LastGet) {
        if let Ok(json) = serde_json::to_string(g) {
            let _ = self.inner.db.write(|c| kv_set(c, LAST_GET_KEY, &json));
        }
    }

    fn plex_scan(&self) -> Arc<dyn super::plexside::PlexServer> {
        self.inner.plex_server.clone()
    }

    fn db(&self) -> &crate::db::DbHandle {
        &self.inner.db
    }
}

fn phase_of(r: &RequestRecord) -> TapPhase {
    let waits = r.wait_until.is_some() || r.comes_out.is_some() || r.message.as_deref().is_some_and(|m| [super::quick::NO_COPY, super::quick::CLIENT_NOTE, super::quick::INDEXER_NOTE].iter().any(|n| m.contains(n)));
    match r.state {
        RequestState::Queued | RequestState::Requested | RequestState::Searching if waits => TapPhase::Waiting,
        RequestState::Queued | RequestState::Requested | RequestState::Searching => TapPhase::Searching,
        RequestState::NotFound => TapPhase::Waiting,
        RequestState::Downloading => TapPhase::Downloading,
        RequestState::Importing if r.blocked.is_some() => TapPhase::Waiting,
        RequestState::Importing | RequestState::Imported => TapPhase::Importing,
        RequestState::Failed => TapPhase::Failed,
    }
}

/// What a tap says while its request hasn't reached Lidarr: the request's
/// own words, unless it's only out of reach.
fn waiting_note(r: &RequestRecord) -> String {
    r.message.clone().filter(|m| !m.is_empty() && m != super::request::QUEUED_NOTE).unwrap_or_else(|| AWAY_NOTE.into())
}

/// The folder Plex scans for an imported song: its file's folder.
fn song_folder(imported: &[String], title: &str) -> Option<String> {
    let want = fold(title);
    let file = imported.iter().find(|p| fold(p.rsplit(['/', '\\']).next().unwrap_or_default()).contains(&want)).or(imported.first())?;
    let n = NormPath::parse(file);
    (n.len() > 1).then(|| file[..file.rfind(['/', '\\']).unwrap_or(0)].to_string()).filter(|f| !f.is_empty())
}

impl Taps {
    pub fn new(lidarr: Lidarr, host: Arc<dyn TapHost>) -> Self {
        Self { lidarr, host, list: Default::default(), following: Default::default(), requests: Default::default(), retried_at: Default::default() }
    }

    /// Whether a tap is the latest now (another may have come meanwhile).
    fn wanted_now(&self, t: &Tap) -> bool {
        self.list.lock().iter().find(|x| x.id == t.id).map_or(t.wanted, |x| x.wanted)
    }

    /// Whether a tap still starts by itself when it lands: the latest, and
    /// not long ago.
    fn plays_now(&self, t: &Tap) -> bool {
        self.wanted_now(t) && t.started.is_none_or(|s| s.elapsed() < PLAYS_WITHIN)
    }

    /// Make one tap the latest.
    fn want_only(&self, id: &str) {
        for t in self.list.lock().iter_mut() {
            t.wanted = t.id == id;
        }
    }

    /// Taps by someone who doesn't own the server become requests.
    pub fn set_requests(&self, asks: crate::asks::Asks) {
        *self.requests.lock() = Some(asks);
    }

    pub fn list(&self) -> Vec<Tap> {
        self.list.lock().clone()
    }

    fn settings(&self) -> crate::settings::Settings {
        crate::settings::load(self.lidarr.db())
    }

    /// A song was tapped.
    pub async fn tap(&self, input: TapInput) -> AppResult<TapOutcome> {
        if !self.settings().lidarr_tap_to_get {
            return Err(AppError::Invalid("Getting songs with a tap is off. Turn it on in Settings > Lidarr > More.".into()));
        }
        if !self.lidarr.is_owner() {
            // Only the owner reaches Lidarr; anyone else's tap asks the owner.
            let Some(asks) = self.requests.lock().clone() else {
                return Err(AppError::Invalid(super::NOT_OWNER.into()));
            };
            let item = crate::asks::wire::AskItem {
                release_group_id: input.release_group_id,
                title: input.title,
                artist: input.artist,
                artist_mbid: input.artist_mbid,
                album: input.album,
                song: true,
                isrc: input.isrc,
                thumb: input.thumb.filter(|t| t.starts_with("https://") || t.starts_with("/ext/https://")),
            };
            asks.request(item).await?;
            return Ok(TapOutcome { tap: None, needs: Some(GetNeeds { kind: "requested".into(), reason: REQUESTED_NOTE.into() }) });
        }
        if !self.lidarr.status().usable() {
            return Err(AppError::Invalid("Set up Lidarr in Settings to get songs you don't have.".into()));
        }
        let started = tokio::time::Instant::now();
        let rgid = match input.release_group_id.as_deref().map(str::trim).filter(|r| crate::artistinfo::is_mbid(r)) {
            Some(r) => r.to_ascii_lowercase(),
            None => {
                let picked = self.lidarr.pick(&input.artist, input.artist_id.as_deref(), &input.title, true, input.isrc.as_deref()).await?;
                match picked.group {
                    Some(g) => g.id,
                    None => {
                        let reason = picked.reason.unwrap_or_else(|| super::mbpick::Refusal::NotFound.message());
                        return Ok(TapOutcome { tap: None, needs: Some(GetNeeds { kind: "refused".into(), reason }) });
                    }
                }
            }
        };
        // Coming already (or here): the same tap, no second grab.
        let fold_title = fold(&input.title);
        // One nothing has turned up for yet is asked for again below.
        let same = |t: &Tap| t.release_group_id == rgid && fold(&t.title) == fold_title;
        let hit = self.list.lock().iter().find(|t| !matches!(t.phase, TapPhase::Failed | TapPhase::Waiting) && same(t)).map(|t| t.id.clone());
        if let Some(id) = hit {
            self.want_only(&id);
            let Some(t) = self.list.lock().iter().find(|t| t.id == id).cloned() else {
                return Err(AppError::Invalid("That song's tap went away. Tap it again.".into()));
            };
            if t.phase == TapPhase::Ready
                && let Some(track) = t.track.clone()
            {
                // In the library since: play it from there.
                tracing::info!(title = %t.title, "lidarr tap: in the library already");
                self.host.play_library(&t, &track, false).await?;
            } else {
                tracing::info!(title = %t.title, "lidarr tap: already coming");
            }
            self.host.changed(&t);
            return Ok(TapOutcome { tap: Some(t), needs: None });
        }
        let album = input.album.clone().unwrap_or_default();
        let req = RequestInput {
            release_group_id: rgid.clone(),
            title: if album.trim().is_empty() { input.title.clone() } else { album.clone() },
            artist: input.artist.clone(),
            artist_id: input.artist_id.clone(),
            artist_mbid: input.artist_mbid.clone(),
            typed: input.typed.clone(),
        };
        if !self.lidarr.typed_confirmed() && req.typed.is_none() {
            return Ok(TapOutcome { tap: None, needs: Some(GetNeeds { kind: "firstTime".into(), reason: "Your first request is confirmed by typing the album's name, once.".into() }) });
        }
        tracing::info!(title = %input.title, release_group = %rgid, "lidarr tap: sent");
        let rec = match self.lidarr.tap_request(req).await {
            Ok(r) => r,
            Err(e) if matches!(e.kind(), "invalid" | "notFound") => {
                tracing::info!(reason = %e.message(), "lidarr tap: needs you");
                return Ok(TapOutcome { tap: None, needs: Some(GetNeeds { kind: "refused".into(), reason: e.message() }) });
            }
            Err(e) => return Err(e),
        };
        self.list.lock().retain(|t| !(t.phase == TapPhase::Waiting && same(t)));
        let mut t = Tap {
            id: uuid::Uuid::new_v4().to_string(),
            title: input.title.trim().to_string(),
            artist: input.artist.trim().to_string(),
            album: if album.trim().is_empty() { rec.title.clone() } else { album },
            release_group_id: rgid.clone(),
            thumb: input.thumb.clone(),
            duration_ms: input.duration_ms,
            phase: phase_of(&rec),
            progress: rec.progress,
            message: rec.message.clone(),
            request_id: rec.id.clone(),
            timings: TapTimings::default(),
            wanted: true,
            from_download: false,
            blocked: rec.blocked.clone(),
            file: None,
            track: None,
            started: Some(started),
            scanned: false,
            imported_at: None,
            moved_at: Some(started),
            flagged: false,
            looked_at: None,
            gave_up: false,
            caught_up_at: None,
        };
        if rec.state == RequestState::Downloading {
            t.timings.found_ms = t.since();
        }
        if rec.state == RequestState::Queued {
            t.message = Some(waiting_note(&rec));
        }
        {
            // The new tap is the latest; only now, so a refusal leaves the last one playing.
            let mut l = self.list.lock();
            for x in l.iter_mut() {
                x.wanted = false;
            }
            l.insert(0, t.clone());
            l.truncate(KEEP_TAPS);
        }
        self.host.changed(&t);
        Ok(TapOutcome { tap: Some(t), needs: None })
    }

    /// "Get another copy" on a request ([`Lidarr::another_copy`]). A tap on
    /// one of its songs starts over with it.
    pub async fn another_copy(&self, request_id: &str, download_id: &str) -> AppResult<RequestRecord> {
        let rec = self.lidarr.another_copy(request_id, download_id).await?;
        // A look that is under way would put the old copy's step back.
        let _one = self.following.lock().await;
        let now = tokio::time::Instant::now();
        let mut changed = Vec::new();
        for t in self.list.lock().iter_mut().filter(|t| t.request_id == rec.id && t.phase != TapPhase::Playing) {
            t.phase = phase_of(&rec);
            t.progress = rec.progress;
            t.message = rec.message.clone();
            t.blocked = None;
            t.file = None;
            t.timings = TapTimings::default();
            (t.started, t.moved_at, t.looked_at, t.caught_up_at) = (Some(now), Some(now), None, None);
            changed.push(t.clone());
        }
        for t in &changed {
            self.host.changed(t);
        }
        Ok(rec)
    }

    /// Follow every live tap once.
    pub async fn follow(&self) {
        let _one = self.following.lock().await;
        // A tap Plex is late with, or one nothing has turned up for, is
        // looked at once a minute, not every couple of seconds.
        let every = |t: &Tap| match t.phase {
            _ if t.flagged => LATE_EVERY,
            TapPhase::Waiting => WAITING_EVERY,
            // Through a home side, no more often than it can carry.
            _ => match self.lidarr.pace() {
                p if p > TAP_EVERY => p,
                _ => Duration::ZERO,
            },
        };
        let due = |t: &Tap| t.phase.live() && t.looked_at.is_none_or(|l| l.elapsed() >= every(t));
        let live: Vec<Tap> = self.list.lock().iter().filter(|t| due(t)).cloned().collect();
        for t in live {
            let next = self.step(t).await;
            let changed = {
                let mut l = self.list.lock();
                match l.iter_mut().find(|x| x.id == next.id) {
                    Some(x) => {
                        // A tap that happened meanwhile owns `wanted`; one given up on lets go.
                        let wanted = x.wanted && !next.gave_up;
                        let changed = *x != Tap { wanted, ..next.clone() };
                        *x = Tap { wanted, ..next };
                        changed.then(|| x.clone())
                    }
                    None => None,
                }
            };
            if let Some(t) = changed {
                self.host.changed(&t);
            }
        }
    }

    /// One look at one tap.
    pub(super) async fn step(&self, mut t: Tap) -> Tap {
        t.looked_at = Some(tokio::time::Instant::now());
        let Some(rec) = self.lidarr.requests().into_iter().find(|r| r.id == t.request_id) else {
            t.phase = TapPhase::Failed;
            t.message = Some("The request for this song isn't on this device any more.".into());
            return t;
        };
        let Some(album_id) = rec.lidarr_album_id else {
            // Still waiting to reach Lidarr: the background retry sends it.
            t.phase = phase_of(&rec);
            t.message = if rec.state == RequestState::Failed { rec.message.clone() } else { Some(waiting_note(&rec)) };
            if rec.state != RequestState::Failed {
                let due = {
                    let mut at = self.retried_at.lock();
                    let due = at.is_none_or(|a| a.elapsed() >= TAP_RETRY_EVERY);
                    if due {
                        *at = Some(tokio::time::Instant::now());
                    }
                    due
                };
                if due {
                    self.lidarr.retry_queued().await.ok();
                }
            }
            return t;
        };
        // In the library already (an earlier get, or Plex was quick).
        if t.track.is_none() {
            let (rgid, album, artist, title) = (t.release_group_id.clone(), t.album.clone(), t.artist.clone(), t.title.clone());
            if let Ok(Some(track)) = self.lidarr.db().read(|c| library_track(c, &rgid, &album, &artist, &title)) {
                return self.in_library(t, track).await;
            }
        }
        let probe = match self.lidarr.probe(album_id, &rec.release_group_id, &rec).await {
            Ok(p) => p,
            Err(e) if e.kind() == "network" => {
                if t.phase != TapPhase::Playing {
                    t.message = Some(AWAY_NOTE.into());
                }
                return t;
            }
            Err(e) => {
                tracing::info!(error = %e, title = %t.title, "lidarr tap: couldn't look at the download; looks again");
                return t;
            }
        };
        // The download went wrong: the request gets another copy or gives
        // up, and the tap says what the request says.
        if probe.trouble {
            return self.trouble(t, rec).await;
        }
        t.blocked = None;
        let state = probe.state.unwrap_or(rec.state);
        let was = (t.phase, t.progress);
        match state {
            RequestState::Searching | RequestState::NotFound | RequestState::Requested | RequestState::Queued | RequestState::Failed => {
                if t.phase == TapPhase::Playing {
                    return t;
                }
                if t.phase != TapPhase::Waiting {
                    t.phase = phase_of(&rec);
                }
                t.message = rec.message.clone();
                if t.phase == TapPhase::Searching && t.moved_at.is_some_and(|m| m.elapsed() >= STILL_LOOKING_AFTER) {
                    t.phase = TapPhase::Waiting;
                }
                if t.phase == TapPhase::Waiting && t.message.is_none() {
                    t.message = Some(super::quick::NO_COPY.into());
                }
            }
            RequestState::Downloading => {
                if t.timings.found_ms.is_none() {
                    t.timings.found_ms = t.since();
                }
                if t.phase != TapPhase::Playing {
                    t.phase = TapPhase::Downloading;
                }
                t.progress = probe.progress;
                t.message = probe.note.clone();
            }
            RequestState::Importing | RequestState::Imported => {
                if t.timings.found_ms.is_none() {
                    t.timings.found_ms = t.since();
                }
                if t.phase != TapPhase::Playing {
                    t.phase = TapPhase::Importing;
                }
                t.progress = None;
                // One Lidarr can't add for a while says so.
                t.message = rec.message.clone().filter(|_| state == RequestState::Importing && rec.state == state);
            }
        }
        if (t.phase, t.progress) != was {
            t.moved_at = Some(tokio::time::Instant::now());
        } else if t.phase == TapPhase::Downloading && t.moved_at.is_some_and(|m| m.elapsed() >= STALLED_AFTER) {
            if t.message.is_none() {
                tracing::info!(title = %t.title, progress = ?t.progress, "lidarr tap: download stalled");
            }
            t.message = t.message.or_else(|| Some(STALLED_NOTE.into()));
        }

        // The file is complete: play it from the download when it's in reach.
        if let Some(path) = probe.finished_at.as_deref() {
            if t.timings.downloaded_ms.is_none() {
                t.timings.downloaded_ms = t.since();
                tracing::info!(title = %t.title, ms = t.timings.downloaded_ms, "lidarr tap: downloaded");
            }
            if t.file.is_none() && self.settings().lidarr_play_arriving {
                let share = crate::musicshare::load(self.lidarr.db());
                t.file = local_path(&share, path).and_then(|p| find_song(&p, &t.title));
                if let Some(f) = t.file.take_if(|f| !right_length(f, t.duration_ms)) {
                    // A whole CD in one file, or a broken one: never played as the song.
                    tracing::info!(title = %t.title, kind = ?f.extension(), "lidarr tap: the file isn't the song's length; waits for the library");
                }
            }
            if let Some(file) = t.file.clone()
                && !t.from_download
                && t.phase != TapPhase::Playing
                && self.plays_now(&t)
            {
                match self.host.play_file(&t, &file).await {
                    Ok(()) => {
                        t.phase = TapPhase::Playing;
                        t.from_download = true;
                        t.timings.playing_ms = t.since();
                        tracing::info!(title = %t.title, ms = t.timings.playing_ms, "lidarr tap: playing from the download");
                    }
                    Err(e) => tracing::info!(error = %e, "lidarr tap: couldn't play the download; waits for the library"),
                }
            }
        }

        // Imported: scan just its folder, and look for it in the library.
        if state == RequestState::Imported {
            if t.timings.downloaded_ms.is_none() {
                t.timings.downloaded_ms = t.since();
            }
            if t.imported_at.is_none() {
                t.imported_at = Some(tokio::time::Instant::now());
            }
            if !t.scanned
                && let Some(folder) = song_folder(&probe.imported, &t.title)
            {
                t.scanned = true;
                match self.lidarr.plex_scan().scan_folder(&folder).await {
                    Ok(()) => tracing::info!(title = %t.title, "lidarr tap: asked Plex to scan the album's folder"),
                    Err(e) => tracing::info!(error = %e, "lidarr tap: Plex's scan didn't go out; its own scan finds it"),
                }
            }
            self.host.refresh_library();
            if !t.flagged && t.imported_at.is_some_and(|i| i.elapsed() >= PLEX_WAIT) {
                t.flagged = true;
                tracing::info!(title = %t.title, "lidarr tap: Plex hasn't shown it");
                self.host.flag_missing(&t);
                if t.from_download {
                    t.message = Some(PLEX_LATE_NOTE.into());
                }
            }
            if t.flagged && t.imported_at.is_some_and(|i| i.elapsed() >= PLEX_GIVE_UP) {
                tracing::info!(title = %t.title, "lidarr tap: Plex never showed it; stops following");
                t.phase = TapPhase::Failed;
                t.gave_up = true;
                t.from_download = false;
                t.message = Some(PLEX_GAVE_UP_NOTE.into());
            }
        }
        t
    }

    /// A download that went wrong. The requests' follow clears it or looks
    /// for another copy; here it's asked to at once, and the tap shows what
    /// came of it.
    async fn trouble(&self, mut t: Tap, rec: RequestRecord) -> Tap {
        let mut rec = rec;
        if t.caught_up_at.is_none_or(|a| a.elapsed() >= CATCH_UP_EVERY) {
            t.caught_up_at = Some(tokio::time::Instant::now());
            match self.lidarr.refresh_statuses().await {
                Ok(list) => rec = list.into_iter().find(|r| r.id == rec.id).unwrap_or(rec),
                Err(e) => tracing::info!(error = %e, title = %t.title, "lidarr tap: couldn't bring the request up to date; looks again"),
            }
        }
        // What's playing from the download plays on; the library's copy still comes.
        if t.phase == TapPhase::Playing && rec.state != RequestState::Failed {
            return t;
        }
        let was = t.phase;
        t.phase = phase_of(&rec);
        t.message = rec.message.clone();
        t.blocked = rec.blocked.clone();
        t.progress = None;
        t.file = None;
        if t.phase != was {
            t.timings.downloaded_ms = None;
            t.moved_at = Some(tokio::time::Instant::now());
            if t.phase == TapPhase::Failed {
                tracing::info!(title = %t.title, reason = t.message.as_deref().unwrap_or_default(), "lidarr tap: failed");
            }
        }
        t
    }

    /// The library has the song: play it (or move to it), and remember the timings.
    async fn in_library(&self, mut t: Tap, track: LibraryTrack) -> Tap {
        if t.timings.in_library_ms.is_none() {
            t.timings.in_library_ms = t.since();
        }
        if t.timings.downloaded_ms.is_none() {
            t.timings.downloaded_ms = t.timings.in_library_ms;
        }
        let played = if t.from_download || self.plays_now(&t) { self.host.play_library(&t, &track, t.from_download).await.unwrap_or(false) } else { false };
        if played && t.timings.playing_ms.is_none() {
            t.timings.playing_ms = t.since();
        }
        tracing::info!(title = %t.title, found = ?t.timings.found_ms, downloaded = ?t.timings.downloaded_ms, playing = ?t.timings.playing_ms, "lidarr tap: in the library");
        self.lidarr.save_last_get(&LastGet { title: t.title.clone(), at: (self.lidarr.inner.clock)(), timings: t.timings.clone() });
        if t.flagged {
            self.host.found(&t);
        }
        t.track = Some(track);
        t.phase = TapPhase::Ready;
        t.from_download = false;
        t.progress = None;
        t.message = None;
        t
    }

    /// Follows taps while any is live.
    pub async fn run(self) {
        loop {
            if self.list.lock().iter().any(|t| t.phase.live()) {
                self.follow().await;
            }
            tokio::time::sleep(TAP_EVERY).await;
        }
    }
}

#[cfg(test)]
pub mod tests_support {
    use super::*;

    /// A tap as the app would see one, for tests outside this module.
    pub fn tap(id: &str, title: &str, artist: &str, album: &str) -> Tap {
        Tap {
            id: id.into(),
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            release_group_id: String::new(),
            thumb: None,
            duration_ms: Some(201_000),
            phase: TapPhase::Downloading,
            progress: None,
            message: None,
            request_id: String::new(),
            timings: TapTimings::default(),
            wanted: true,
            from_download: false,
            blocked: None,
            file: None,
            track: None,
            started: None,
            scanned: false,
            imported_at: None,
            moved_at: None,
            flagged: false,
            looked_at: None,
            gave_up: false,
            caught_up_at: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_fold_to_letters_and_digits() {
        assert_eq!(fold("Dawn (Live) - 2019!"), "dawnlive2019");
        assert_eq!(fold("  "), "");
    }

    #[test]
    fn the_songs_file_is_found_in_a_finished_download() {
        let d = tempfile::tempdir().unwrap();
        let album = d.path().join("Northlight - Second Wind (2024) [FLAC]");
        std::fs::create_dir_all(album.join("CD1")).unwrap();
        for f in ["CD1/01 - Rise.flac", "CD1/02 - Dawn.flac", "CD1/03 - Dawn Again.flac", "cover.jpg"] {
            std::fs::write(album.join(f), b"x").unwrap();
        }
        assert_eq!(find_song(&album, "Dawn").unwrap(), album.join("CD1/02 - Dawn.flac"));
        assert_eq!(find_song(&album, "Rise").unwrap(), album.join("CD1/01 - Rise.flac"));
        assert!(find_song(&album, "Nothing Like It").is_none());
        let single = d.path().join("single");
        std::fs::create_dir(&single).unwrap();
        std::fs::write(single.join("track.mp3"), b"x").unwrap();
        assert_eq!(find_song(&single, "Whatever It's Called").unwrap(), single.join("track.mp3"), "the only song there");
        assert_eq!(find_song(&single.join("track.mp3"), "x").unwrap(), single.join("track.mp3"));
        assert!(find_song(&album.join("cover.jpg"), "x").is_none());
    }

    #[test]
    fn only_a_file_about_the_songs_length_is_the_song() {
        let d = tempfile::tempdir().unwrap();
        let file = |name: &str, secs: u32| {
            let p = d.path().join(name);
            std::fs::write(&p, super::super::tap_tests::silence(secs)).unwrap();
            p
        };
        let song = file("song.flac", 200);
        assert!(right_length(&song, Some(201_000)));
        assert!(right_length(&song, Some(240_000)), "another version");
        assert!(right_length(&song, None));
        assert!(!right_length(&file("cd.flac", 2_900), Some(201_000)), "a whole CD in one file");
        assert!(!right_length(&file("cd.flac", 2_900), None));
        assert!(!right_length(&file("sample.flac", 20), Some(201_000)));
        let junk = d.path().join("junk.flac");
        std::fs::write(&junk, b"fLaC").unwrap();
        assert!(!right_length(&junk, None), "can't be read");
        assert!(!right_length(&d.path().join("gone.flac"), None));
    }

    #[test]
    fn a_song_named_with_a_number_is_found_by_its_whole_name() {
        let d = tempfile::tempdir().unwrap();
        for f in ["01 - 1999.flac", "02 - 7.flac", "03 - 99 Problems.flac", "04 - Rise (Remastered).flac", "1-05 Dawn.flac", "06 - 2000.flac"] {
            std::fs::write(d.path().join(f), b"x").unwrap();
        }
        assert_eq!(find_song(d.path(), "1999").unwrap(), d.path().join("01 - 1999.flac"));
        assert_eq!(find_song(d.path(), "7").unwrap(), d.path().join("02 - 7.flac"), "not 07 or any name with a 7 in its number");
        assert_eq!(find_song(d.path(), "99 Problems").unwrap(), d.path().join("03 - 99 Problems.flac"));
        assert_eq!(find_song(d.path(), "Rise").unwrap(), d.path().join("04 - Rise (Remastered).flac"));
        assert_eq!(find_song(d.path(), "Dawn").unwrap(), d.path().join("1-05 Dawn.flac"), "disc and track number");
        assert!(find_song(d.path(), "5").is_none(), "a track number is never the title");
        std::fs::write(d.path().join("07 - 1984 (Live).flac"), b"x").unwrap();
        assert_eq!(find_song(d.path(), "1984").unwrap(), d.path().join("07 - 1984 (Live).flac"));
        assert_eq!(without_number("01 - Dawn"), "Dawn");
        assert_eq!(without_number("1999"), "1999");
        assert_eq!(without_number("2Dawn"), "2Dawn");
    }

    #[test]
    fn a_download_is_opened_through_the_share_mapping_or_where_lidarr_has_it() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("complete/Second Wind")).unwrap();
        let share = crate::musicshare::ShareMap {
            music: vec![crate::musicshare::FolderPair { server: "/data".into(), local: d.path().to_string_lossy().into() }],
            ..Default::default()
        };
        assert_eq!(local_path(&share, "/data/complete/Second Wind").unwrap(), d.path().join("complete/Second Wind"));
        assert!(local_path(&share, "/data/complete/Nope").is_none(), "not there (yet)");
        let here = d.path().join("complete/Second Wind");
        assert_eq!(local_path(&Default::default(), &here.to_string_lossy()).unwrap(), here, "Lidarr on this computer");
        assert!(local_path(&Default::default(), "").is_none());
    }

    #[test]
    fn plex_scans_the_imported_songs_folder() {
        let files = vec!["/music/Northlight/Second Wind (2024)/01 - Rise.flac".to_string(), "/music/Northlight/Second Wind (2024)/02 - Dawn.flac".to_string()];
        assert_eq!(song_folder(&files, "Dawn").as_deref(), Some("/music/Northlight/Second Wind (2024)"));
        assert_eq!(song_folder(&[], "Dawn"), None);
    }
}
