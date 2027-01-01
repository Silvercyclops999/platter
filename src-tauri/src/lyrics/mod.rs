//! Lyrics for the lyrics view and the full-window view (docs/IPC.md
//! `lyrics_get`).
//!
//! Candidates in order: the song's server (a sidecar .lrc or .txt file, or
//! the server's own lyrics), then lyrics the user wrote in the app, then
//! LRCLIB when its setting is on (the exact lookup, then every title search
//! hit), then a transcription made on this computer. The user's own lyrics
//! go first instead when they asked for that (for the song, or for every
//! song in Settings). See [`candidates`] for the rule that picks one, and
//! [`checker`] for the check against the recording. LRCLIB answers are
//! cached in SQLite (found: 30 days, none: 7 days); the server's aren't (it
//! keeps its own).
//!
//! Layout:
//! - [`lrclib`]     the LRCLIB requests and match rules (pure)
//! - [`cache`]      the `lyrics_cache` table
//! - [`user`]       the `user_lyrics` table (the lyrics editor's saves)
//! - [`live`]       whether a track is a live version (borrowed timing)
//! - [`candidates`] the candidates and which one shows (pure)
//! - [`check`]      comparing heard words with lyrics, offsets, drift (pure)
//! - [`checker`]    the check's worker and its tables
//! - [`fit`]        words found for another version, fitted to this one (pure)
//! - [`choice`]     the user's pick and timing offset per song
//! - [`pronounce`] romanised lines under lyrics (local)
//! - [`publish`]   sharing to LRCLIB (challenge, proof of work, publish)
//! - [`share`]     when sharing a transcription is offered, and its commands
//! - [`translate`] translation through the service the user set
//! - [`commands`]   the Tauri commands and the Plex side
//!
//! A source being down isn't "no lyrics": when nothing else was found the
//! answer is the `unavailable` notice (the view offers Retry), and the
//! failure is never cached.

pub mod cache;
pub mod candidates;
pub mod check;
pub mod checker;
pub mod choice;
pub mod commands;
pub mod encoding;
pub mod fit;
pub mod live;
pub mod lrclib;
pub mod pronounce;
pub mod publish;
pub mod share;
pub mod transcribe;
pub mod translate;
pub mod user;

#[cfg(test)]
mod match_tests;
#[cfg(test)]
mod share_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod trust_tests;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use rusqlite::{Connection, OptionalExtension, params};

use crate::artistinfo::http::InfoHttp;
use crate::artistinfo::limit::Limiter;
use crate::db::DbHandle;
use crate::db::queries::now_s;
use crate::error::{AppError, AppResult};
use crate::plex::details::{LyricLine, LyricWord, Lyrics, LyricsSource, parse_lyrics_text};
use crate::share::matching::exact_key;
use candidates::{Candidate, Decision, Note, Notice, Origin, SongFacts, Stored};
use check::Verdict;
use checker::{AudioCheck, CheckJob, JobCand};
use choice::Choice;
use lrclib::Query;

/// LRCLIB has no published limit; stay gentle.
pub const LRCLIB_GAP: Duration = Duration::from_millis(500);

pub const CREDIT: &str = "Lyrics from LRCLIB";
pub const CREDIT_MATCHED: &str = "Lyrics from LRCLIB, matched by title";

/// The server side: a track's lyrics from its server, if it has some.
#[async_trait]
pub trait ServerLyrics: Send + Sync {
    async fn lyrics(&self, track_id: &str) -> AppResult<Option<Lyrics>>;
}

/// The name the server side had when Plex was the only server.
pub use ServerLyrics as PlexLyrics;

/// What LRCLIB is asked about a library track: the track artist (or the
/// album artist), title, album and length. A compilation's "Various
/// Artists" names nobody, so it's never sent (the artist is left empty).
fn track_query(c: &Connection, id: &str) -> AppResult<Option<Query>> {
    Ok(c.query_row(
        "SELECT title, album_title, artist_title, track_artist, duration_ms FROM tracks WHERE id = ?1",
        params![id],
        |r| {
            let album_artist: String = r.get(2)?;
            let track_artist: Option<String> = r.get(3)?;
            let artist = track_artist.filter(|a| !a.trim().is_empty()).unwrap_or(album_artist);
            Ok(Query {
                title: r.get(0)?,
                album: r.get(1)?,
                artist: if various_artists(&artist) { String::new() } else { artist },
                duration_ms: r.get::<_, Option<i64>>(4)?.unwrap_or(0),
            })
        },
    )
    .optional()?)
}

/// "Various Artists" and its usual spellings.
pub(crate) fn various_artists(a: &str) -> bool {
    matches!(exact_key(a).as_str(), "various artists" | "various" | "va" | "various artist")
}

/// The first artist of a credit naming several ("A feat. B", "A & B",
/// "A, B"), as written; None when it names one.
fn lead_artist(credit: &str) -> Option<String> {
    if crate::share::matching::artist_names(credit).len() < 2 {
        return None;
    }
    let lower = credit.to_lowercase();
    let cut = [" feat. ", " feat ", " ft. ", " featuring ", " with ", " x ", " vs. ", " & ", " and ", ", ", " / ", "; "]
        .iter()
        .filter_map(|sep| lower.find(sep))
        .min()?;
    // Lowercasing kept the byte offsets (plain letters): cut the original.
    let lead = if lower.len() == credit.len() && credit.is_char_boundary(cut) { &credit[..cut] } else { &lower[..cut] };
    let lead = lead.trim();
    (!lead.is_empty()).then(|| lead.to_owned())
}

/// The LRCLIB queries for a track, in order: as credited, then with only
/// the lead artist when the credit names several.
fn lrclib_queries(q: Query) -> Vec<Query> {
    let lead = lead_artist(&q.artist);
    let mut out = vec![q];
    if let Some(a) = lead {
        let first = Query { artist: a, ..out[0].clone() };
        out.push(first);
    }
    out
}

/// Most extra searches for a song nothing was found for as credited.
const WIDER_MAX: usize = 5;

/// One wider search.
struct Wider {
    /// The song under this artist's name. Its own title stays: it says how
    /// well a hit fits.
    q: Query,
    /// The title sent.
    title: String,
    whose: Whose,
}

/// The wider searches for a song nothing was found for: under the lead
/// artist, then the names it may also be listed under, first with the title's
/// note about the version, then without any notes (the search wants every
/// word it's sent). Ones `tried` already asked are left out.
fn wider_queries(q: &Query, names: &[OtherName], tried: &[Query]) -> Vec<Wider> {
    // An instrumental isn't looked up as the song it's made from.
    if candidates::core_title(&q.title).is_empty() || candidates::title_says_instrumental(&q.title) {
        return Vec::new();
    }
    let lead = OtherName { name: lead_artist(&q.artist).unwrap_or_else(|| q.artist.clone()), whose: Whose::Song };
    let guests: Vec<OtherName> = candidates::guests(&q.title).into_iter().map(|name| OtherName { name, whose: Whose::Guest }).collect();
    let mut seen: Vec<(String, String)> =
        tried.iter().map(|t| (asked_artist(t), candidates::without_guests(&t.title).to_lowercase())).collect();
    let mut out = Vec::new();
    for title in [candidates::without_guests(&q.title), candidates::plain_title(&q.title)] {
        for n in std::iter::once(&lead).chain(names).chain(guests.iter().take(2)) {
            let key = (n.name.trim().to_lowercase(), title.to_lowercase());
            if key.0.is_empty() || various_artists(&n.name) || seen.contains(&key) {
                continue;
            }
            seen.push(key);
            out.push(Wider { q: Query { artist: n.name.clone(), ..q.clone() }, title: title.clone(), whose: n.whose });
            if out.len() == WIDER_MAX {
                return out;
            }
        }
    }
    out
}

/// Another name a song may be listed under.
struct OtherName {
    name: String,
    whose: Whose,
}

/// Whose name a song was looked for under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Whose {
    /// Credited on the song, or another name of someone who is.
    Song,
    /// A guest its title names. They may have their own song of that name,
    /// so it's this one only when it's just as long.
    Guest,
    /// A mixtape's DJ, say: they may have their own song of that name.
    Other,
}

/// Other names the song may be listed under: the names its artists also go
/// by in this library (two library artists with one MusicBrainz id, or
/// joined by the user), then the album's artist.
fn other_names(c: &Connection, id: &str) -> AppResult<Vec<OtherName>> {
    let Some((album_artist, track_artist)) = c
        .query_row("SELECT artist_title, track_artist FROM tracks WHERE id = ?1", params![id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })
        .optional()?
    else {
        return Ok(Vec::new());
    };
    let groups = crate::stats::aliases::groups(c)?;
    let same = |name: &str| -> Vec<String> {
        let Some(root) = groups.get(&name.trim().to_lowercase()) else { return Vec::new() };
        let mut v: Vec<String> = groups.iter().filter(|(_, r)| *r == root).map(|(k, _)| k.clone()).collect();
        v.sort();
        v
    };
    let credit = track_artist.filter(|a| !a.trim().is_empty()).unwrap_or_else(|| album_artist.clone());
    let lead = lead_artist(&credit).unwrap_or_else(|| credit.clone());
    let also = same(&lead);
    let credited = crate::share::matching::artist_names(&credit);
    let album_sure = also.contains(&album_artist.trim().to_lowercase())
        || crate::share::matching::artist_names(&album_artist).iter().any(|a| credited.contains(a));
    let whose = if album_sure { Whose::Song } else { Whose::Other };
    let mut out: Vec<OtherName> = also.into_iter().map(|name| OtherName { name, whose: Whose::Song }).collect();
    let album_also = same(&album_artist);
    // A credited album artist first: more songs are listed under it.
    let at = if album_sure { 0 } else { out.len() };
    out.insert(at, OtherName { name: album_artist, whose });
    out.extend(album_also.into_iter().map(|name| OtherName { name, whose }));
    Ok(out)
}

/// The artist as asked about: "A feat. B" and "A" are two questions.
fn asked_artist(q: &Query) -> String {
    q.artist.trim().to_lowercase()
}

fn get_key(q: &Query) -> String {
    format!("lrclib2|get|{}|{}|{}|{}", asked_artist(q), exact_key(&q.title), exact_key(&q.album), q.seconds())
}

fn search_key(q: &Query) -> String {
    format!("lrclib4|search|{}|{}", asked_artist(q), exact_key(&q.title))
}

fn wider_key(w: &Wider) -> String {
    format!("lrclib4|wide|{}|{}|{}", asked_artist(&w.q), exact_key(&w.q.title), w.title.to_lowercase())
}

/// Cached or fetched LRCLIB text to lyrics.
fn to_lyrics(body: &str, matched: bool) -> Option<Lyrics> {
    let mut l = parse_lyrics_text(body);
    if l.lines.is_empty() {
        return None;
    }
    l.source = LyricsSource::Lrclib;
    l.credit = Some(if matched { CREDIT_MATCHED } else { CREDIT }.to_owned());
    Some(l)
}

/// Sources found by artist and title rather than read from this file: their
/// timing belongs to whichever version they were written against.
pub fn borrows_timing(source: LyricsSource) -> bool {
    matches!(source, LyricsSource::Plex | LyricsSource::Lrclib)
}

fn is_zero(n: &i32) -> bool {
    *n == 0
}

/// `lyrics_get`'s answer: the lyrics, whether their timing comes from
/// another version of the song (a live take shown with studio lyrics), and
/// what the check against the recording said. With a `notice` the lyrics
/// are empty: the view says why instead.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Shown {
    #[serde(flatten)]
    pub lyrics: Lyrics,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub borrowed_timing: bool,
    /// Checked, not checked, or being checked against the recording.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<Note>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<Notice>,
    /// The candidate shown (or held back, with `notice`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pick: Option<String>,
    /// The user picked these for the song.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub chosen: bool,
    /// The user's timing nudge, already applied.
    #[serde(skip_serializing_if = "is_zero")]
    pub offset_ms: i32,
    /// The measured shift where the lyrics start, already applied.
    #[serde(skip_serializing_if = "is_zero")]
    pub auto_offset_ms: i32,
    /// The timing was stretched to follow drift.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub retimed: bool,
    /// Other lyrics found for the song say something quite different.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub disagree: bool,
    /// Found without timing and lined up to this recording here.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub timed_here: bool,
    /// Written words where this version follows them, and what was heard in
    /// the recording where it doesn't.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pieced: bool,
}

impl Shown {
    fn notice(n: Notice, pick: Option<String>) -> Self {
        Self { notice: Some(n), pick, ..Default::default() }
    }

    pub(crate) fn has_words(&self) -> bool {
        self.notice.is_none()
    }
}

/// One candidate as the "Wrong lyrics?" picker lists it.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateInfo {
    pub key: String,
    pub origin: Origin,
    pub source: LyricsSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    pub synced: bool,
    /// What the check against the recording said, if it ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<Verdict>,
    /// Found for the released version while this song is another version.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub other_version: bool,
    /// The first few lines.
    pub preview: Vec<String>,
    /// Shown now.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub shown: bool,
}

/// `lyrics_candidates`: everything found for a song, and the user's choice.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateList {
    pub items: Vec<CandidateInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pick: Option<String>,
    pub offset_ms: i32,
    /// The check against the recording can run.
    pub can_check: bool,
}

/// Lyrics from the song's server, the user, LRCLIB and transcription,
/// checked against the recording when it can be. Cheap to clone.
#[derive(Clone)]
pub struct LyricsService {
    inner: Arc<Inner>,
}

struct Inner {
    db: DbHandle,
    http: Arc<dyn InfoHttp>,
    plex: Arc<dyn PlexLyrics>,
    limiter: Limiter,
    sw: Switches,
    /// The check against the recording, once it exists.
    checker: RwLock<Option<Arc<dyn AudioCheck>>>,
    /// The server's answers for the last few tracks, reused for a short
    /// while: a nudge, a pick or a check landing asks for the lyrics again,
    /// and the server's text hasn't changed since.
    server_cache: Mutex<Vec<(String, Instant, Option<Lyrics>)>>,
    server_ttl: Duration,
    /// The last few songs' lyrics put together from written and heard lines,
    /// by what they were made of: the same few are asked for again and again.
    fits: Fits,
}

/// The heard lyrics and the hashes of the written ones, with the result.
type Fits = Mutex<Vec<(Lyrics, Vec<String>, Option<fit::Fitted>)>>;

/// How many of those are kept.
const FITS_MAX: usize = 8;

/// How long the server's lyrics for a track are reused.
pub const SERVER_TTL: Duration = Duration::from_secs(90);
/// How many tracks' server lyrics are kept.
const SERVER_CACHE_MAX: usize = 16;

/// The switches lyrics read from Settings.
#[derive(Clone)]
pub struct Switches {
    /// "Lyrics from LRCLIB when Plex has none".
    pub lrclib: Arc<AtomicBool>,
    /// "Prefer my own lyrics over Plex's".
    pub prefer_own: Arc<AtomicBool>,
    /// "Show auto-transcribed lyrics".
    pub show_auto: Arc<AtomicBool>,
    /// "Show borrowed timing on live versions".
    pub live_timing: Arc<AtomicBool>,
    /// "Fix lyrics timing automatically".
    pub fix_timing: Arc<AtomicBool>,
    /// "Use released lyrics for other versions".
    pub released_ok: Arc<AtomicBool>,
    /// "Look for official lyrics before transcribing".
    pub official_first: Arc<AtomicBool>,
}

impl Default for Switches {
    fn default() -> Self {
        Self {
            lrclib: Default::default(),
            prefer_own: Default::default(),
            show_auto: Arc::new(AtomicBool::new(true)),
            live_timing: Default::default(),
            fix_timing: Arc::new(AtomicBool::new(true)),
            released_ok: Default::default(),
            official_first: Arc::new(AtomicBool::new(true)),
        }
    }
}

fn on(b: &AtomicBool) -> bool {
    b.load(Ordering::Relaxed)
}

/// Everything found for a song and what to show.
struct Resolved {
    track_id: String,
    cands: Vec<Candidate>,
    verdicts: Vec<(String, String, Stored)>,
    /// The audio check's own, before the transcription had its say.
    checked: Vec<(String, String, Stored)>,
    facts: SongFacts,
    choice: Choice,
    shown: Option<Shown>,
    /// A source couldn't be asked (so "nothing found" isn't "none").
    failed: bool,
    /// LRCLIB says the song is an instrumental.
    instrumental: bool,
    /// This recording's transcription, shown or not: lyrics found without
    /// timing are lined up to it.
    heard: Option<Lyrics>,
    /// Candidates that transcription vouches for but whose timing belongs
    /// to a recording put together differently, by key.
    mistimed: Vec<String>,
}

/// Words of this recording that no written line has, or of written lines
/// nobody sings in it, from here up: the lyrics are another version's.
const OTHER_VERSION_WORDS: usize = 12;
/// Written lines put on a song nothing found was the lyrics of have to be at
/// least this much of its words: less is a phrase two songs share.
const PIECED_SHARE: f32 = 0.2;

/// A transcription whose last line is this much before the lyrics' last one
/// stopped partway.
const HEARD_STOPPED_MS: u32 = 30_000;

/// Nothing heard for this long before the song ends says nothing about the
/// lyrics' last lines.
const UNHEARD_MS: i64 = 60_000;

/// Records of the same title this close in length are the same cut.
const SAME_CUT_S: f64 = 1.0;
/// Another cut of an unreleased song when the length is further off.
const OTHER_CUT_S: f64 = 10.0;

/// Words the hearing has to differ by, and as a share of the song, before
/// lyrics just as long as the song and in time with it are another version's.
const SAME_LENGTH_WORDS: usize = 30;
const SAME_LENGTH_SHARE: f32 = 0.25;

/// Sets of lyrics put together at most: one song can have dozens.
const PIECED_SETS: usize = 8;

/// Published lyrics this much further from the words heard than the best
/// ones found aren't vouched for (another version's verses).
const HEARD_NEAR_BEST: f32 = 0.1;

impl Resolved {
    /// Compare what was found with this recording's transcription, when
    /// there is one: a transcription may mishear words, but it's plenty to
    /// tell which published lyrics are the ones sung. Works on every
    /// device, with no speech model and no audio. The check's own match
    /// stands. Asked again whenever more was found, since the best match
    /// decides which others count.
    fn ask_heard(&mut self) {
        let Some(heard) = &self.heard else { return };
        self.verdicts = self.checked.clone();
        self.mistimed.clear();
        let mut found: Vec<(usize, check::SongMatch)> = Vec::new();
        for (i, c) in self.cands.iter().enumerate() {
            if c.checkable() && !verdict_in(&self.verdicts, c).is_some_and(|v| v.verdict.matched()) {
                found.extend(check::judge_song(heard, &c.lyrics, self.as_long(c)).map(|m| (i, m)));
            }
        }
        let best = found.iter().map(|(_, m)| m.score).fold(0.0, f32::max);
        for (i, m) in found {
            let c = &self.cands[i];
            if c.origin != Origin::Server && m.score < best - HEARD_NEAR_BEST {
                continue;
            }
            if !m.timing_fits {
                self.mistimed.push(c.key.clone());
            }
            let verdict = if m.points.is_empty() { Verdict::Match } else { Verdict::MatchOffset };
            self.verdicts.retain(|(k, h, _)| !(*k == c.key && *h == c.hash));
            self.verdicts.push((c.key.clone(), c.hash.clone(), Stored { verdict, score: m.score, points: m.points }));
        }
    }
}

impl Resolved {
    /// The transcription backs something found, or there is none to ask.
    /// Lyrics it can't back don't end the search for better ones.
    fn backed(&self) -> bool {
        self.heard.is_none() || candidates::winner(&self.cands, |c| verdict_in(&self.verdicts, c)).is_some()
    }
}

impl Resolved {
    /// The lyrics were written for a recording as long as this one.
    fn as_long(&self, c: &Candidate) -> bool {
        c.duration_ms.is_some_and(|d| (d - self.facts.duration_ms).abs() as f64 <= candidates::SYNC_CLOSE_S * 1000.0)
    }

    /// The song's words line by line: written lines where they're sung in
    /// this recording and what was heard where they aren't. `shown` is the
    /// candidate that would show whole, if one would. None when that one is
    /// this very version, or nothing found fits.
    fn pieced(&self, shown: Option<usize>, fits: &Fits) -> Option<Shown> {
        let heard = self.heard.as_ref()?;
        let score = |c: &Candidate| verdict_in(&self.verdicts, c).filter(|v| v.verdict.matched()).map_or(0.0, |v| v.score);
        if let Some(c) = shown.map(|i| &self.cands[i])
            && !(c.checkable() && (self.facts.other_version || c.other_version || c.unsure || self.mistimed.contains(&c.key)))
        {
            return None;
        }
        // The hearing gave up partway through words it agrees with: it can't
        // say what's sung in the rest.
        let last = |l: &Lyrics| l.timed.iter().rev().find(|t| !t.text.trim().is_empty()).map_or(0, |t| t.start_ms);
        if let Some(c) = shown.map(|i| &self.cands[i])
            && self.as_long(c)
            && score(c) > 0.0
            && !self.mistimed.contains(&c.key)
            && last(&c.lyrics) > last(heard) + HEARD_STOPPED_MS
        {
            return None;
        }
        // Never another artist's song of that name, or lyrics neither the
        // transcription nor the check found in this recording.
        let usable = |c: &Candidate| {
            c.checkable() && (!c.unsure || c.other_version || score(c) > 0.0) && verdict_in(&self.verdicts, c).is_none_or(|v| v.verdict != Verdict::NoMatch)
        };
        let mut sets: Vec<&Candidate> = self.cands.iter().filter(|c| usable(c)).collect();
        // The one that would show first, then the closest to what was heard.
        sets.sort_by(|a, b| {
            let first = |c: &Candidate| shown.is_some_and(|i| self.cands[i].key == c.key);
            first(b).cmp(&first(a)).then(score(b).total_cmp(&score(a)))
        });
        sets.truncate(PIECED_SETS);
        let hashes: Vec<String> = sets.iter().map(|c| c.hash.clone()).collect();
        let known = fits.lock().iter().find(|(h, w, _)| h == heard && *w == hashes).map(|(_, _, f)| f.clone());
        let f = known.unwrap_or_else(|| {
            let f = fit::fit(heard, &sets.iter().map(|c| &c.lyrics).collect::<Vec<_>>());
            let mut fits = fits.lock();
            fits.insert(0, (heard.clone(), hashes, f.clone()));
            fits.truncate(FITS_MAX);
            f
        })?;
        // A good part of the song went by unheard, and the lyrics go on.
        if shown.is_some() && f.tail >= OTHER_VERSION_WORDS && self.facts.duration_ms > last(heard) as i64 + UNHEARD_MS {
            return None;
        }
        let differs = f.guessed.max(f.unsung).max(f.again);
        let enough = match shown.map(|i| &self.cands[i]) {
            // Just as long and in time: mostly mishearings, unless a verse is new.
            Some(c) if self.as_long(c) && !self.mistimed.contains(&c.key) => {
                differs >= SAME_LENGTH_WORDS && differs as f32 >= SAME_LENGTH_SHARE * (f.written + f.guessed) as f32
            }
            Some(_) => differs >= OTHER_VERSION_WORDS,
            None => f.written >= OTHER_VERSION_WORDS && f.written as f32 >= PIECED_SHARE * (f.written + f.guessed) as f32,
        };
        tracing::debug!(written = f.written, heard = f.guessed, left_out = f.unsung, enough, "lyrics fitted to this version");
        if !enough {
            return None;
        }
        let main = sets[f.from];
        let mut l = f.lyrics;
        (l.source, l.credit) = (main.lyrics.source, main.lyrics.credit.clone());
        Some(Shown { lyrics: l, pick: Some(main.key.clone()), check: Some(Note::Checked), timed_here: true, pieced: true, ..Default::default() })
    }
}

/// A web search for a song's words: its title without the notes about the
/// version, and who it's by.
fn web_search_url(q: &Query) -> String {
    let title = candidates::plain_title(&q.title);
    let title = if title.is_empty() { q.title.trim() } else { &title };
    let words = [title, q.artist.trim(), "lyrics"].iter().filter(|w| !w.is_empty()).copied().collect::<Vec<_>>().join(" ");
    let mut u = url::Url::parse("https://www.google.com/search").expect("valid search url");
    u.query_pairs_mut().append_pair("q", &words);
    u.into()
}

/// `plain` lined up to the words of a transcription of the recording.
fn timed_to(plain: &Lyrics, heard: &Lyrics) -> Option<Lyrics> {
    use transcribe::lines::{Segment, Word};
    let segments: Vec<Segment> = heard
        .timed
        .iter()
        .map(|line| {
            let words = line
                .words
                .iter()
                .enumerate()
                .map(|(i, w)| {
                    let end = line.words.get(i + 1).map_or(w.start_ms + 300, |n| n.start_ms.max(w.start_ms + 1));
                    Word { start_ms: w.start_ms, end_ms: end, text: w.text.clone() }
                })
                .collect();
            Segment { words, sure: None }
        })
        .collect();
    let lines = transcribe::align::time_plain(&plain.lines, &segments)?;
    let timed = lines
        .iter()
        .map(|line| {
            let n = line.words.len();
            let words = line
                .words
                .iter()
                .enumerate()
                .map(|(i, w)| LyricWord { start_ms: w.start_ms, text: if i + 1 < n { format!("{} ", w.text) } else { w.text.clone() } })
                .collect();
            LyricLine { start_ms: line.start_ms, text: line.text(), words, guess: false }
        })
        .collect();
    Some(Lyrics { synced: true, lines: plain.lines.clone(), timed, credit: plain.credit.clone(), source: plain.source })
}

fn verdict_in<'a>(v: &'a [(String, String, Stored)], c: &Candidate) -> Option<&'a Stored> {
    v.iter().find(|(k, h, _)| *k == c.key && *h == c.hash).map(|(_, _, s)| s)
}

impl LyricsService {
    pub fn new(db: DbHandle, http: Arc<dyn InfoHttp>, plex: Arc<dyn PlexLyrics>, switches: Switches) -> Self {
        Self::make(db, http, plex, switches, LRCLIB_GAP, SERVER_TTL)
    }

    /// With another gap between LRCLIB requests, and the server's answers
    /// not reused (tests change them between calls).
    pub fn with_gap(db: DbHandle, http: Arc<dyn InfoHttp>, plex: Arc<dyn PlexLyrics>, switches: Switches, gap: Duration) -> Self {
        Self::make(db, http, plex, switches, gap, Duration::ZERO)
    }

    /// Reuse the server's answers for `ttl` (tests).
    pub fn with_server_ttl(db: DbHandle, http: Arc<dyn InfoHttp>, plex: Arc<dyn PlexLyrics>, switches: Switches, gap: Duration, ttl: Duration) -> Self {
        Self::make(db, http, plex, switches, gap, ttl)
    }

    fn make(db: DbHandle, http: Arc<dyn InfoHttp>, plex: Arc<dyn PlexLyrics>, switches: Switches, gap: Duration, ttl: Duration) -> Self {
        Self {
            inner: Arc::new(Inner {
                db,
                http,
                plex,
                limiter: Limiter::with_gap(gap),
                sw: switches,
                checker: RwLock::new(None),
                server_cache: Mutex::new(Vec::new()),
                fits: Default::default(),
                server_ttl: ttl,
            }),
        }
    }

    /// The server's lyrics for a track, reused for a short while.
    async fn server_lyrics(&self, track_id: &str) -> AppResult<Option<Lyrics>> {
        let ttl = self.inner.server_ttl;
        if !ttl.is_zero() {
            let mut cache = self.inner.server_cache.lock();
            cache.retain(|(_, at, _)| at.elapsed() < ttl);
            if let Some((_, _, l)) = cache.iter().find(|(id, _, _)| id == track_id) {
                return Ok(l.clone());
            }
        }
        let got = self.inner.plex.lyrics(track_id).await?;
        if !ttl.is_zero() {
            let mut cache = self.inner.server_cache.lock();
            cache.retain(|(id, _, _)| id != track_id);
            cache.push((track_id.to_owned(), Instant::now(), got.clone()));
            if cache.len() > SERVER_CACHE_MAX {
                cache.remove(0);
            }
        }
        Ok(got)
    }

    /// "Look again": forget what was remembered about a song's lyrics (the
    /// server's answer and LRCLIB's "none found"), so the next ask goes out.
    pub async fn look_again(&self, track_id: &str) -> AppResult<()> {
        self.inner.server_cache.lock().retain(|(id, _, _)| id != track_id);
        let id = track_id.to_owned();
        let asked = self.inner.db.read_async(move |c| Ok(track_query(c, &id)?.map(|q| (q, other_names(c, &id))))).await?;
        let Some((q, names)) = asked else {
            return Ok(());
        };
        let asked = lrclib_queries(q);
        let mut keys: Vec<String> = asked.iter().flat_map(|q| [get_key(q), search_key(q)]).collect();
        keys.extend(wider_queries(&asked[0], &names?, &asked).iter().map(wider_key));
        self.inner.db.write_async(move |c| keys.iter().try_for_each(|k| cache::forget_miss(c, k))).await
    }

    /// Connect the check against the recording.
    pub fn set_checker(&self, c: Arc<dyn AudioCheck>) {
        *self.inner.checker.write() = Some(c);
    }

    /// The check, when it can run now.
    fn checker(&self) -> Option<Arc<dyn AudioCheck>> {
        self.inner.checker.read().clone().filter(|c| c.available())
    }

    /// The track's lyrics, or None when there are none to show (or a source
    /// is down and nothing else was found).
    pub async fn get(&self, track_id: &str) -> AppResult<Option<Lyrics>> {
        Ok(self.shown(track_id).await?.filter(Shown::has_words).map(|s| s.lyrics))
    }

    /// "Show auto-transcribed lyrics" is on.
    pub fn shows_auto(&self) -> bool {
        on(&self.inner.sw.show_auto)
    }

    /// The lyrics as the lyrics view shows them (docs/IPC.md `lyrics_get`).
    ///
    /// The user's pick for the song wins. Otherwise [`candidates::decide`]
    /// picks; a candidate the check hasn't judged yet is sent to it. Shown
    /// lyrics the check matched are moved by the measured offset (and
    /// stretched for drift) when "Fix lyrics timing automatically" is on.
    /// Unchecked LRCLIB timing is kept only within the stricter length
    /// rule. On a live version, unchecked lyrics found by artist and title
    /// carry another version's timing: they come back unsynced and marked
    /// `borrowed_timing`, unless "Show borrowed timing on live versions" is
    /// on (then they keep their times, still marked). The user's timing
    /// nudge applies last.
    pub async fn shown(&self, track_id: &str) -> AppResult<Option<Shown>> {
        let shown = self.resolve(track_id, false).await?.shown;
        self.note_for_search(track_id, shown.as_ref());
        Ok(shown)
    }

    /// Lyric search (crate::lyricsearch) looks in what songs have shown. An
    /// empty result may be a server that is down, so only the user's "no
    /// lyrics" pick takes a song out. Off the caller's path: the writer may
    /// be busy with a sync.
    fn note_for_search(&self, track_id: &str, shown: Option<&Shown>) {
        if !user::valid_track_id(track_id) {
            return;
        }
        let words = shown.filter(|s| s.has_words()).map(|s| (s.lyrics.clone(), s.lyrics.source == LyricsSource::Auto));
        let none = shown.is_some_and(|s| matches!(s.notice, Some(Notice::ChosenNone)));
        if words.is_none() && !none {
            return;
        }
        let (db, id) = (self.inner.db.clone(), track_id.to_owned());
        tokio::spawn(async move {
            // Most views change nothing: check on a reader before waiting for the writer.
            if let Some((l, auto)) = words.clone() {
                let id = id.clone();
                if db.read_async(move |c| Ok(crate::lyricsearch::holds(c, &id, &l, auto))).await.unwrap_or(false) {
                    return;
                }
            }
            let _ = db
                .write_async(move |c| {
                    match words {
                        Some((l, auto)) => crate::lyricsearch::note_or_log(c, &id, &l, auto),
                        None => crate::lyricsearch::forget_or_log(c, &id),
                    }
                    Ok(())
                })
                .await;
        });
    }

    /// Everything found for the song ("Wrong lyrics?"): every candidate,
    /// its check result, and the user's choice.
    pub async fn candidates(&self, track_id: &str) -> AppResult<CandidateList> {
        let r = self.resolve(track_id, true).await?;
        let shown = r.shown.as_ref().and_then(|s| s.pick.clone().filter(|_| s.has_words()));
        let items = r
            .cands
            .iter()
            .map(|c| {
                let lines: Vec<String> = if c.lyrics.synced && !c.lyrics.timed.is_empty() {
                    c.lyrics.timed.iter().map(|t| t.text.clone()).collect()
                } else {
                    c.lyrics.lines.clone()
                };
                CandidateInfo {
                    key: c.key.clone(),
                    origin: c.origin,
                    source: c.lyrics.source,
                    album: c.album.clone(),
                    duration_ms: c.duration_ms,
                    synced: c.lyrics.synced,
                    check: verdict_in(&r.verdicts, c).map(|v| v.verdict),
                    other_version: c.other_version,
                    preview: lines.into_iter().filter(|l| !l.trim().is_empty()).take(3).collect(),
                    shown: shown.as_deref() == Some(c.key.as_str()),
                }
            })
            .collect();
        Ok(CandidateList { items, pick: r.choice.pick, offset_ms: r.choice.offset_ms, can_check: self.checker().is_some() })
    }

    async fn resolve(&self, track_id: &str, full: bool) -> AppResult<Resolved> {
        let sw = &self.inner.sw;
        let id = track_id.to_owned();
        let (facts, choice, verdicts) = self
            .inner
            .db
            .read_async(move |c| {
                let facts = candidates::song_facts(c, &id)?;
                let choice = if user::valid_track_id(&id) { choice::get(c, &id)? } else { None };
                Ok((facts, choice.unwrap_or_default(), checker::stored_all(c, &id, now_s())?))
            })
            .await?;
        let facts = facts.unwrap_or_default();
        let mut out = Resolved {
            track_id: track_id.to_owned(),
            cands: Vec::new(),
            checked: verdicts.clone(),
            verdicts,
            facts,
            choice,
            shown: None,
            failed: false,
            instrumental: false,
            heard: None,
            mistimed: Vec::new(),
        };
        if out.choice.pick.as_deref() == Some(choice::NONE) && !full {
            out.shown = Some(Shown::notice(Notice::ChosenNone, None));
            return Ok(out);
        }
        let checker = self.checker();
        let picked = out.choice.pick.is_some();
        // Without the check (and without a pick), stop at the first usable
        // stage: LRCLIB isn't asked when the server has lyrics.
        let lazy = !full && !picked && checker.is_none();
        let released_ok = on(&sw.released_ok);

        // The user's own, the server's, and a transcription (kept for last).
        let own = self.own(track_id).await?;
        let id = track_id.to_owned();
        out.heard = match own.as_ref().filter(|o| o.auto.is_some()) {
            Some(o) => o.lyrics(),
            // Behind the user's own lyrics, for their timing.
            None => self.inner.db.read_async(move |c| user::heard(c, &id)).await?,
        }
        .filter(|l| l.synced);
        let auto = own
            .as_ref()
            .filter(|o| o.auto.is_some() && on(&sw.show_auto))
            .and_then(|o| o.lyrics())
            .map(|l| Candidate::new("auto", Origin::Auto, l));
        let mine = own.as_ref().filter(|o| o.auto.is_none());
        let prefer = mine.is_some_and(|o| o.prefer || on(&sw.prefer_own));
        let mine = mine.and_then(|o| o.lyrics()).map(|l| Candidate::new("user", Origin::User, l));
        if prefer && let Some(m) = &mine {
            out.cands.push(m.clone());
        }
        // The user's own lyrics first: the server isn't asked.
        let skip_server = lazy && prefer && mine.is_some();
        if !skip_server {
            match self.server_lyrics(track_id).await {
                Ok(Some(l)) => {
                    let mut c = Candidate::new("server", Origin::Server, l);
                    c.other_version = out.facts.other_version && c.lyrics.source == LyricsSource::Plex;
                    out.cands.push(c);
                }
                Ok(None) => {}
                Err(e) if e.kind() == "invalid" => return Err(e),
                Err(e) => {
                    tracing::debug!(kind = e.kind(), "server lyrics unavailable");
                    out.failed = true;
                }
            }
        }
        if !prefer && let Some(m) = mine {
            out.cands.push(m);
        }
        // Lyrics saved in the music file itself, unless the server gave the
        // same. The user's own go first.
        let id = track_id.to_owned();
        let in_file = self.inner.db.read_async(move |c| crate::tags::store::lyrics(c, &id)).await?;
        if let Some(mut l) = in_file.as_deref().and_then(user::to_lyrics) {
            l.source = LyricsSource::File;
            let c = Candidate::new("file", Origin::Server, l);
            if !out.cands.iter().any(|o| o.hash == c.hash) {
                out.cands.push(c);
            }
        }
        let settled = |cands: &[Candidate], verdicts: &[(String, String, Stored)]| {
            matches!(candidates::decide(cands, |c| verdict_in(verdicts, c), false, released_ok), Decision::Show { .. })
        };
        out.ask_heard();
        if !(lazy && out.backed() && settled(&out.cands, &out.verdicts)) && on(&sw.lrclib) {
            self.add_lrclib(track_id, &mut out, lazy, settled).await?;
        }
        if let Some(a) = auto {
            out.cands.push(a);
        }
        out.ask_heard();
        out.shown = self.pick(&out, checker.as_deref());
        Ok(out)
    }

    /// LRCLIB's candidates: the exact lookup, then (unless that settled it)
    /// every search hit not already found.
    async fn add_lrclib(
        &self,
        track_id: &str,
        out: &mut Resolved,
        lazy: bool,
        settled: impl Fn(&[Candidate], &[(String, String, Stored)]) -> bool,
    ) -> AppResult<()> {
        let id = track_id.to_owned();
        let Some(q) = self.inner.db.read_async(move |c| track_query(c, &id)).await? else {
            return Ok(());
        };
        if q.title.trim().is_empty() || q.artist.trim().is_empty() {
            return Ok(());
        }
        // As credited, then (when that found nothing) with only the lead
        // artist: LRCLIB lists "A feat. B" or "A & B" under "A".
        let asked = lrclib_queries(q);
        for q in &asked {
            let mut found = false;
            let Some(exact) = self.lrclib_exact(q).await? else {
                // LRCLIB couldn't be asked: "couldn't ask", not "none".
                out.failed = true;
                return Ok(());
            };
            if let Some(r) = exact {
                if r.instrumental {
                    out.instrumental = true;
                }
                found |= self.push_record(out, q, r, Origin::LrclibExact, Whose::Song);
            }
            if lazy {
                out.ask_heard();
                if out.backed() && settled(&out.cands, &out.verdicts) {
                    return Ok(());
                }
            }
            // A search wants every word it's sent, and the guests are
            // rarely part of the title there.
            let sent = Query { title: candidates::without_guests(&q.title), ..q.clone() };
            match self.lrclib_search(q, &search_key(q), &lrclib::search_url(&sent)).await? {
                Some(hits) => {
                    for r in hits {
                        found |= self.push_record(out, q, r, Origin::LrclibSearch, Whose::Song);
                    }
                }
                None => {
                    out.failed = true;
                    return Ok(());
                }
            }
            if found || out.instrumental {
                return Ok(());
            }
        }
        // Nothing under the song's own names: a wider look.
        let id = track_id.to_owned();
        let names = self.inner.db.read_async(move |c| other_names(c, &id)).await?;
        for w in wider_queries(&asked[0], &names, &asked) {
            let mut found = false;
            let sent = Query { title: w.title.clone(), ..w.q.clone() };
            match self.lrclib_search(&w.q, &wider_key(&w), &lrclib::search_url(&sent)).await? {
                Some(hits) => {
                    for r in hits {
                        found |= self.push_record(out, &w.q, r, Origin::LrclibSearch, w.whose);
                    }
                }
                None => {
                    out.failed = true;
                    break;
                }
            }
            if found {
                break;
            }
        }
        Ok(())
    }

    /// Add a record's lyrics, found under `q`'s artist, who is `whose`.
    /// True when they're the song's own, so nothing wider needs asking.
    fn push_record(&self, out: &mut Resolved, q: &Query, r: lrclib::Record, origin: Origin, whose: Whose) -> bool {
        // The exact lookup answers for this very title.
        let fit = lrclib::fit(q, &r);
        let version = origin == Origin::LrclibSearch && fit == Some(lrclib::Fit::Version);
        // The same title at the same length is the same cut of the song.
        let off = r.duration.map_or(f64::INFINITY, |d| (d - q.duration_ms as f64 / 1000.0).abs());
        let same_cut = fit == Some(lrclib::Fit::Same) && off <= SAME_CUT_S;
        let sure = whose == Whose::Song || (whose == Whose::Guest && same_cut);
        let own = sure && !version;
        let Some(text) = r.text(true) else { return false };
        let Some(l) = to_lyrics(&text, origin == Origin::LrclibSearch) else { return false };
        let hash = check::lyrics_hash(&l);
        if out.cands.iter().any(|c| c.hash == hash) {
            return own;
        }
        let mut c = Candidate::new(candidates::lrclib_key(&hash), origin, l);
        let rec_album = r.album_name.clone().unwrap_or_default();
        c.sync_ok = candidates::lrclib_sync_ok(q.duration_ms, &q.album, r.duration, Some(&rec_album));
        // A plain release for a song that is itself another version is what
        // "Use released lyrics for other versions" is about.
        c.unsure = !sure || (version && candidates::has_version_note(&r.track_name));
        // Lyrics for unreleased albums are often another cut's, listed under
        // the album all the same: the length gives those away.
        let own_album = candidates::album_matches(&q.album, &rec_album) && off <= OTHER_CUT_S;
        c.other_version = sure && !same_cut && (version || (out.facts.other_version && !own_album));
        c.album = r.album_name;
        c.duration_ms = r.duration.map(|d| (d * 1000.0).round() as i64);
        out.cands.push(c);
        own
    }

    /// What to show from what was found (and ask the check about the rest).
    fn pick(&self, r: &Resolved, checker: Option<&dyn AudioCheck>) -> Option<Shown> {
        let sw = &self.inner.sw;
        let verdict = |c: &Candidate| verdict_in(&r.verdicts, c);
        // The user's pick, when it's still there.
        if let Some(p) = r.choice.pick.as_deref()
            && let Some(idx) = r.cands.iter().position(|c| c.key == p)
        {
            let c = &r.cands[idx];
            let note = verdict(c).filter(|v| v.verdict.matched() && c.checkable()).map(|_| Note::Checked);
            // A chosen transcription still has its timing measured.
            if let Some(ch) = checker
                && c.origin == Origin::Auto
                && c.lyrics.synced
                && verdict(c).is_none()
            {
                let job = JobCand { key: c.key.clone(), hash: c.hash.clone(), lyrics: c.lyrics.clone() };
                self.send_check(r, ch, vec![job]);
            }
            let mut s = self.build(r, idx, note, true);
            s.chosen = true;
            return Some(s);
        }
        let released_ok = on(&sw.released_ok);
        let decision = candidates::decide(&r.cands, verdict, checker.is_some(), released_ok);
        if let Some(ch) = checker {
            self.ask_check(r, ch);
        }
        // Only what was heard can say which lines this version has.
        let whole = match decision {
            Decision::Show { idx, .. } if r.cands[idx].origin != Origin::Auto => Some(idx),
            _ => None,
        };
        if on(&sw.show_auto)
            && let Some(mut s) = r.pieced(whole, &self.inner.fits)
        {
            // The transcription's own steady offset, when it was measured.
            let heard = r.cands.iter().find(|c| c.origin == Origin::Auto).and_then(verdict);
            if on(&sw.fix_timing)
                && let Some(v) = heard.filter(|v| v.verdict.matched() && !v.points.is_empty())
            {
                check::retime(&mut s.lyrics, &v.points, 0);
                s.auto_offset_ms = v.points[0].offset_ms;
                s.retimed = v.points.len() > 1;
            }
            if r.choice.offset_ms != 0 {
                check::retime(&mut s.lyrics, &[], r.choice.offset_ms);
                s.offset_ms = r.choice.offset_ms;
            }
            return Some(s);
        }
        match decision {
            Decision::Show { idx, note } => {
                let mut s = self.build(r, idx, note, false);
                if note == Some(Note::NotChecked) {
                    s.disagree = candidates::disagrees(&r.cands, idx, verdict);
                }
                Some(s)
            }
            Decision::Held { idx } => Some(Shown::notice(Notice::VersionHeld, Some(r.cands[idx].key.clone()))),
            Decision::Notice(n) => Some(Shown::notice(n, None)),
            // Nothing to show: say why when it isn't plain "none".
            Decision::Nothing if r.instrumental || r.facts.instrumental => Some(Shown::notice(Notice::Instrumental, None)),
            Decision::Nothing if r.failed => Some(Shown::notice(Notice::Unavailable, None)),
            Decision::Nothing => None,
        }
    }

    /// Send the candidates the check hasn't judged (before the one that
    /// already won) to the check.
    fn ask_check(&self, r: &Resolved, ch: &dyn AudioCheck) {
        let verdict = |c: &Candidate| verdict_in(&r.verdicts, c);
        let winner = candidates::winner(&r.cands, verdict);
        let todo: Vec<JobCand> = r.cands[..winner.unwrap_or(r.cands.len())]
            .iter()
            .filter(|c| c.measured() && verdict(c).is_none())
            .map(|c| JobCand { key: c.key.clone(), hash: c.hash.clone(), lyrics: c.lyrics.clone() })
            .collect();
        self.send_check(r, ch, todo);
    }

    fn send_check(&self, r: &Resolved, ch: &dyn AudioCheck, todo: Vec<JobCand>) {
        if todo.is_empty() || r.facts.duration_ms <= 0 {
            return;
        }
        ch.request(CheckJob {
            track_id: r.track_id.clone(),
            duration_ms: r.facts.duration_ms.clamp(0, u32::MAX as i64) as u32,
            cands: todo,
            fix_timing: on(&self.inner.sw.fix_timing),
        });
    }

    /// The shown lyrics for a candidate: timing fixed, unsynced or marked
    /// borrowed as the rules say, then the user's nudge.
    fn build(&self, r: &Resolved, idx: usize, note: Option<Note>, chosen: bool) -> Shown {
        let sw = &self.inner.sw;
        let mut c = &r.cands[idx];
        let mut note = note;
        let v = verdict_in(&r.verdicts, c).filter(|v| v.verdict.matched());
        let mut s = Shown { check: note, pick: Some(c.key.clone()), ..Default::default() };
        let mut l = c.lyrics.clone();
        if let Some(v) = v {
            // Matched against this recording: its timing is this recording's.
            if r.mistimed.contains(&c.key) {
                candidates::unsync(&mut l);
            } else if l.synced && on(&sw.fix_timing) && !v.points.is_empty() {
                check::retime(&mut l, &v.points, 0);
                s.auto_offset_ms = v.points[0].offset_ms;
                s.retimed = v.points.len() > 1;
            }
        } else {
            if !chosen && matches!(c.origin, Origin::LrclibExact | Origin::LrclibSearch) && !c.sync_ok {
                candidates::unsync(&mut l);
            }
            if l.synced && c.borrows_timing() && r.facts.live {
                if !on(&sw.live_timing) {
                    // A transcription of this very recording beats words
                    // timed to another version.
                    if !chosen
                        && let Some(a) = r.cands.iter().find(|a| a.origin == Origin::Auto && a.lyrics.synced)
                    {
                        c = a;
                        note = None;
                        l = a.lyrics.clone();
                        s = Shown { check: note, pick: Some(c.key.clone()), ..Default::default() };
                    } else {
                        candidates::unsync(&mut l);
                        s.borrowed_timing = true;
                    }
                } else {
                    s.borrowed_timing = true;
                }
            }
        }
        // Found without timing (or with another version's): the real words
        // lined up to what was heard in this recording.
        if !l.synced
            && c.origin != Origin::Auto
            && let Some(t) = r.heard.as_ref().and_then(|h| timed_to(&user::sung(&l), h))
        {
            l = t;
            s.borrowed_timing = false;
            s.timed_here = true;
        }
        if l.synced && r.choice.offset_ms != 0 {
            check::retime(&mut l, &[], r.choice.offset_ms);
            s.offset_ms = r.choice.offset_ms;
        }
        s.lyrics = l;
        s
    }

    /// Whether a source other than transcription has lyrics for the track
    /// (asked before transcribing an album or the background batch).
    pub async fn has_other(&self, track_id: &str) -> bool {
        if let Ok(Some(o)) = self.own(track_id).await {
            return o.auto.is_none();
        }
        // No row of its own, so whatever get finds is the server's or
        // LRCLIB's. Found without timing, the song is still written down,
        // so they can be lined up to it.
        let Ok(r) = self.resolve(track_id, false).await else { return false };
        self.note_for_search(track_id, r.shown.as_ref());
        let Some(s) = r.shown.as_ref().filter(|s| s.has_words() && s.lyrics.synced) else { return false };
        // Another version's words: the song is written down too, to know
        // which of the lines it has. Not when that wouldn't be used.
        let borrowed = r.cands.iter().any(|c| c.other_version && s.pick.as_deref() == Some(c.key.as_str()));
        !borrowed || s.chosen || !on(&self.inner.sw.show_auto)
    }

    /// Official synced lyrics for a song about to be transcribed (or
    /// transcribed already): every synced set its sources have (the server's
    /// own, files next to the song, LRCLIB's lookup and search), checked
    /// against the recording now when they haven't been. Unknown when
    /// "Look for official lyrics before transcribing" or the check is off,
    /// or the user chose the transcription for this song.
    pub async fn official_synced(&self, track_id: &str) -> transcribe::Official {
        use transcribe::Official;
        if !on(&self.inner.sw.official_first) {
            return Official::Unknown;
        }
        let Some(ch) = self.checker() else { return Official::Unknown };
        let r = match self.resolve(track_id, true).await {
            Ok(r) => r,
            Err(e) => {
                tracing::debug!(kind = e.kind(), "official lyrics couldn't be gathered");
                return Official::Unknown;
            }
        };
        if r.choice.pick.as_deref() == Some("auto") {
            return Official::Unknown;
        }
        let synced: Vec<&Candidate> = r.cands.iter().filter(|c| c.checkable() && c.lyrics.synced && !r.mistimed.contains(&c.key)).collect();
        let matched = |verdicts: &[(String, String, Stored)], c: &Candidate| verdict_in(verdicts, c).is_some_and(|v| v.verdict.matched());
        // Another version of a song: a match in a few places doesn't say every
        // verse is the same, so it's still written down (see [`fit`]).
        let fits = on(&self.inner.sw.show_auto) && r.choice.pick.is_none();
        let whole = |c: &Candidate| !fits || !c.other_version;
        if synced.iter().any(|c| whole(c) && matched(&r.verdicts, c)) {
            return Official::Matched;
        }
        let todo: Vec<JobCand> = synced
            .iter()
            .filter(|c| verdict_in(&r.verdicts, c).is_none())
            .map(|c| JobCand { key: c.key.clone(), hash: c.hash.clone(), lyrics: c.lyrics.clone() })
            .collect();
        if todo.is_empty() {
            return Official::NoneMatched;
        }
        if r.facts.duration_ms <= 0 {
            return Official::Unknown;
        }
        ch.check_now(CheckJob {
            track_id: r.track_id.clone(),
            duration_ms: r.facts.duration_ms.clamp(0, u32::MAX as i64) as u32,
            cands: todo,
            fix_timing: on(&self.inner.sw.fix_timing),
        })
        .await;
        let id = track_id.to_owned();
        let Ok(verdicts) = self.inner.db.read_async(move |c| checker::stored_all(c, &id, now_s())).await else {
            return Official::Unknown;
        };
        if synced.iter().any(|c| whole(c) && matched(&verdicts, c)) { Official::Matched } else { Official::NoneMatched }
    }

    /// The track's own lyrics, as saved by the editor.
    pub async fn own(&self, track_id: &str) -> AppResult<Option<user::OwnLyrics>> {
        if !user::valid_track_id(track_id) {
            return Ok(None);
        }
        let id = track_id.to_owned();
        self.inner.db.read_async(move |c| user::get(c, &id)).await
    }

    /// Save the track's own lyrics (LRC or plain lines).
    pub async fn save_own(&self, track_id: &str, text: &str, prefer: bool) -> AppResult<()> {
        if !user::valid_track_id(track_id) {
            return Err(AppError::Invalid("track id".into()));
        }
        let text = user::clean(text)?;
        let id = track_id.to_owned();
        let now = now_s();
        self.inner.db.write_async(move |c| user::put(c, &id, &text, prefer, now)).await
    }

    /// A web search for the song's lyrics, for "Find the words online".
    pub async fn web_search(&self, track_id: &str) -> AppResult<String> {
        let id = track_id.to_owned();
        let q = self.inner.db.read_async(move |c| track_query(c, &id)).await?;
        let q = q.ok_or_else(|| AppError::Invalid("track id".into()))?;
        Ok(web_search_url(&q))
    }

    /// Remove the track's own lyrics. True when there were some.
    pub async fn delete_own(&self, track_id: &str) -> AppResult<bool> {
        if !user::valid_track_id(track_id) {
            return Ok(false);
        }
        let id = track_id.to_owned();
        self.inner.db.write_async(move |c| user::delete(c, &id)).await
    }

    /// Every track with its own lyrics.
    pub async fn own_ids(&self) -> AppResult<Vec<String>> {
        self.inner.db.read_async(user::ids).await
    }

    // ------------------------------------------------------------ choices

    /// The user's choice for a song.
    pub async fn choice(&self, track_id: &str) -> AppResult<Choice> {
        if !user::valid_track_id(track_id) {
            return Ok(Choice::default());
        }
        let id = track_id.to_owned();
        Ok(self.inner.db.read_async(move |c| choice::get(c, &id)).await?.unwrap_or_default())
    }

    /// Set a song's choice. Returns it as stored (for the sync file).
    pub async fn set_choice(&self, track_id: &str, next: Choice) -> AppResult<Choice> {
        if !user::valid_track_id(track_id) {
            return Err(AppError::Invalid("track id".into()));
        }
        choice::check(&next)?;
        let (id, now, c2) = (track_id.to_owned(), now_s(), next.clone());
        self.inner.db.write_async(move |c| choice::put(c, &id, &c2, now)).await?;
        Ok(next)
    }

    /// Pick lyrics for a song: a candidate key, "none", or None for
    /// automatic. A new pick starts with no timing offset.
    pub async fn choose(&self, track_id: &str, pick: Option<String>) -> AppResult<Choice> {
        let cur = self.choice(track_id).await?;
        let offset_ms = if cur.pick == pick { cur.offset_ms } else { 0 };
        self.set_choice(track_id, Choice { pick, offset_ms }).await
    }

    /// The song's timing offset (the nudge buttons, "Tap to sync").
    pub async fn set_offset(&self, track_id: &str, offset_ms: i32) -> AppResult<Choice> {
        let cur = self.choice(track_id).await?;
        self.set_choice(track_id, Choice { pick: cur.pick, offset_ms: check::round_100(offset_ms as i64) }).await
    }

    /// How many songs have a choice.
    pub async fn choice_count(&self) -> AppResult<usize> {
        Ok(self.inner.db.read_async(choice::all).await?.len())
    }

    /// Forget every choice; the songs that had one.
    pub async fn clear_choices(&self) -> AppResult<Vec<String>> {
        self.inner.db.write_async(|c| choice::clear(c)).await
    }

    // ------------------------------------------------------------ LRCLIB

    /// A cached LRCLIB reply, or None when there's none fresh.
    async fn cached(&self, key: &str) -> AppResult<Option<Option<String>>> {
        let (k, now) = (key.to_owned(), now_s());
        Ok(self
            .inner
            .db
            .read_async(move |c| cache::get(c, &k))
            .await?
            .filter(|row| row.expires_at > now)
            .map(|row| row.body))
    }

    async fn remember(&self, key: &str, body: Option<String>) -> AppResult<()> {
        let (key, now) = (key.to_owned(), now_s());
        self.inner
            .db
            .write_async(move |c| {
                cache::prune(c, now)?;
                cache::put(c, &key, body.as_deref(), false, now)
            })
            .await
    }

    /// The exact lookup: Some(record or none found), or None when LRCLIB
    /// couldn't be asked.
    async fn lrclib_exact(&self, q: &Query) -> AppResult<Option<Option<lrclib::Record>>> {
        let key = get_key(q);
        if let Some(body) = self.cached(&key).await? {
            return Ok(Some(body.and_then(|b| lrclib::parse_get(b.as_bytes()).ok().flatten())));
        }
        let resp = match self.inner.limiter.get(self.inner.http.as_ref(), &lrclib::get_url(q), &[]).await {
            Ok(r) => r,
            Err(e) => {
                tracing::info!(kind = e.kind(), "lyrics lookup failed");
                return Ok(None);
            }
        };
        let rec = match resp.status {
            200 => match lrclib::parse_get(&resp.body) {
                Ok(r) => r,
                Err(e) => {
                    tracing::info!(kind = e.kind(), "lyrics reply unreadable");
                    return Ok(None);
                }
            },
            404 => None,
            s => {
                tracing::info!(status = s, "lyrics lookup answered with an error");
                return Ok(None);
            }
        };
        // Asked, not cached: what came back (no titles).
        tracing::info!(
            found = rec.is_some(),
            synced = rec.as_ref().is_some_and(|r| r.synced()),
            instrumental = rec.as_ref().is_some_and(|r| r.instrumental),
            "lyrics looked up online"
        );
        let body = rec.as_ref().and_then(|r| serde_json::to_string(r).ok());
        self.remember(&key, body).await?;
        Ok(Some(rec))
    }

    /// A title search at `url`, remembered under `key`: Some(the hits that
    /// fit the song), or None when LRCLIB couldn't be asked.
    async fn lrclib_search(&self, q: &Query, key: &str, url: &str) -> AppResult<Option<Vec<lrclib::Record>>> {
        if let Some(body) = self.cached(key).await? {
            return Ok(Some(body.and_then(|b| lrclib::search_hits(q, b.as_bytes()).ok()).unwrap_or_default()));
        }
        let resp = match self.inner.limiter.get(self.inner.http.as_ref(), url, &[]).await {
            Ok(r) => r,
            Err(e) => {
                tracing::info!(kind = e.kind(), "lyrics search failed");
                return Ok(None);
            }
        };
        if !resp.ok() {
            tracing::info!(status = resp.status, "lyrics search answered with an error");
            return Ok(None);
        }
        let hits = match lrclib::search_hits(q, &resp.body) {
            Ok(h) => h,
            Err(e) => {
                tracing::info!(kind = e.kind(), "lyrics search reply unreadable");
                return Ok(None);
            }
        };
        tracing::info!(hits = hits.len(), synced = hits.iter().filter(|r| r.synced()).count(), "lyrics searched online");
        let body = (!hits.is_empty()).then(|| serde_json::to_string(&hits).ok()).flatten();
        self.remember(key, body).await?;
        Ok(Some(hits))
    }
}
