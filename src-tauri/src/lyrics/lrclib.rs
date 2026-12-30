//! LRCLIB (lrclib.net): a free, keyless lyrics database. Two requests are
//! used: `/api/get` with the artist, title, album and duration (an exact
//! lookup), and `/api/search` with the artist and title only, for songs the
//! exact lookup misses (unreleased songs, other editions) or when the exact
//! answer doesn't settle it. Every search hit for the same song is a
//! candidate (see [`fit`] and lyrics::candidates). Only those words and the
//! duration are sent.

use serde::Deserialize;

use crate::error::{AppError, AppResult};
use super::candidates::{core_title, has_version_note, title_says_instrumental};
use crate::share::matching::{artist_names, artists_match, exact_key};

pub const BASE: &str = "https://lrclib.net/api";

/// What a lookup sends.
#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    pub artist: String,
    pub title: String,
    pub album: String,
    pub duration_ms: i64,
}

impl Query {
    pub fn seconds(&self) -> i64 {
        (self.duration_ms + 500) / 1000
    }
}

/// The exact lookup URL.
pub fn get_url(q: &Query) -> String {
    let mut u = url::Url::parse(&format!("{BASE}/get")).expect("valid base url");
    u.query_pairs_mut()
        .append_pair("artist_name", &q.artist)
        .append_pair("track_name", &q.title)
        .append_pair("album_name", &q.album)
        .append_pair("duration", &q.seconds().to_string());
    u.into()
}

/// The search URL (artist and title only).
pub fn search_url(q: &Query) -> String {
    let mut u = url::Url::parse(&format!("{BASE}/search")).expect("valid base url");
    u.query_pairs_mut()
        .append_pair("artist_name", &q.artist)
        .append_pair("track_name", &q.title);
    u.into()
}

/// One LRCLIB record.
#[derive(Debug, Clone, Default, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Record {
    #[serde(default)]
    pub track_name: String,
    #[serde(default)]
    pub artist_name: String,
    #[serde(default)]
    pub album_name: Option<String>,
    #[serde(default)]
    pub duration: Option<f64>,
    #[serde(default)]
    pub instrumental: bool,
    #[serde(default)]
    pub plain_lyrics: Option<String>,
    #[serde(default)]
    pub synced_lyrics: Option<String>,
}

fn has_text(s: &Option<String>) -> bool {
    s.as_deref().is_some_and(|t| !t.trim().is_empty())
}

impl Record {
    pub fn synced(&self) -> bool {
        has_text(&self.synced_lyrics)
    }

    pub fn usable(&self) -> bool {
        !self.instrumental && (self.synced() || has_text(&self.plain_lyrics))
    }

    /// The text to keep: synced lyrics when allowed and present, else plain.
    pub fn text(&self, allow_synced: bool) -> Option<String> {
        if !self.usable() {
            return None;
        }
        if allow_synced && self.synced() {
            return self.synced_lyrics.clone();
        }
        if has_text(&self.plain_lyrics) {
            return self.plain_lyrics.clone();
        }
        // Only synced lyrics, but they can't be trusted to line up: keep the
        // words without their times.
        self.synced_lyrics.as_deref().map(|s| {
            crate::plex::details::parse_lyrics_text(s).lines.join("\n")
        })
    }
}

fn decode<T: serde::de::DeserializeOwned>(body: &[u8]) -> AppResult<T> {
    serde_json::from_slice(body).map_err(|e| AppError::Decode(format!("lyrics reply: {e}")))
}

/// The exact lookup's reply: the record, or None when it has no words.
/// An instrumental record is kept (it has no words to show, but says the
/// song is an instrumental).
pub fn parse_get(body: &[u8]) -> AppResult<Option<Record>> {
    let r: Record = decode(body)?;
    Ok((r.usable() || r.instrumental).then_some(r))
}

/// How well a record's artist and title fit the song asked about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Fit {
    /// The same title.
    Same,
    /// The same title but for an edition note ("Remastered 2011").
    Edition,
    /// The same song in another version ("Song (Demo)" and "Song"): shown
    /// only once the words are known to be the ones sung.
    Version,
}

/// Most records of other versions kept from one search.
const VERSIONS_MAX: usize = 5;

/// Whether a record is the song asked about, by its names. The artist may be
/// credited differently ("A & B", "A, B", "A feat. B"), or lead with
/// someone else who is credited on the song.
pub fn fit(q: &Query, r: &Record) -> Option<Fit> {
    let ours = artist_names(&q.artist);
    let artist_ok = exact_key(&r.artist_name) == exact_key(&q.artist)
        || artists_match(&q.artist, &r.artist_name)
        || artist_names(&r.artist_name).first().is_some_and(|lead| ours.contains(lead));
    let core = core_title(&q.title);
    if !artist_ok || core.is_empty() {
        return None;
    }
    if exact_key(&r.track_name) == exact_key(&q.title) {
        return Some(Fit::Same);
    }
    if core != core_title(&r.track_name) {
        return None;
    }
    if !has_version_note(&q.title) && !has_version_note(&r.track_name) {
        return Some(Fit::Edition);
    }
    // The song's words don't belong on its instrumental.
    (!title_says_instrumental(&q.title)).then_some(Fit::Version)
}

/// Every search hit for the song with some words: the same title first,
/// then the closest length (synced first on a tie). Other versions of the
/// song only when nothing has its own title.
pub fn search_hits(q: &Query, body: &[u8]) -> AppResult<Vec<Record>> {
    let hits: Vec<Record> = decode(body)?;
    let secs = q.duration_ms as f64 / 1000.0;
    let diff = |r: &Record| r.duration.map(|d| (d - secs).abs()).unwrap_or(f64::INFINITY);
    let mut out: Vec<(Fit, Record)> = hits.into_iter().filter(Record::usable).filter_map(|r| fit(q, &r).map(|f| (f, r))).collect();
    out.sort_by(|(fa, a), (fb, b)| fa.cmp(fb).then(diff(a).total_cmp(&diff(b))).then(b.synced().cmp(&a.synced())));
    if out.first().is_some_and(|(f, _)| *f != Fit::Version) {
        out.retain(|(f, _)| *f != Fit::Version);
    } else {
        out.truncate(VERSIONS_MAX);
    }
    Ok(out.into_iter().map(|(_, r)| r).collect())
}
