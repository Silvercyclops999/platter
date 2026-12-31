//! Matching imported songs to the library through `identity::`.
//!
//! Each song becomes a [`SongKey`] from its names (and ISRC and length when
//! the file has them), and the song index ranks the candidates: ISRC first,
//! then folded names with lengths within the slack, then names alone. The
//! result is one of:
//!
//! - matched: a clear best candidate
//! - unsure: something close but not clearly the same recording (another
//!   version, or several songs on other albums with no length to decide);
//!   these wait in the review queue
//! - missing: nothing in the library
//!
//! Unreleased songs in the library never match (that rule is in identity).

use std::collections::HashMap;

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::SongIn;
use crate::db::merge::Rank;
use crate::error::AppResult;
use crate::identity::index::{Candidate, lookup_from};
use crate::identity::{Context, MatchKind, SongKey, Tier, fold};

/// Most candidates kept for the review queue.
pub const MAX_CANDIDATES: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    Matched,
    Unsure,
    Missing,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Matched => "matched",
            Status::Unsure => "unsure",
            Status::Missing => "missing",
        }
    }

    pub fn parse(s: &str) -> Status {
        match s {
            "matched" => Status::Matched,
            "unsure" => Status::Unsure,
            _ => Status::Missing,
        }
    }
}

/// The rule that matched, as stored and shown.
pub fn tier_name(t: Tier) -> &'static str {
    match t {
        Tier::Isrc => "isrc",
        Tier::RecordingMbid => "recordingId",
        Tier::PlexTrackMbid => "trackId",
        Tier::Fingerprint => "fingerprint",
        Tier::Text => "names",
        Tier::TextOtherVersion => "otherVersion",
    }
}

/// How one song came out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub status: Status,
    /// The library song, when matched.
    pub track_id: Option<String>,
    pub tier: Option<Tier>,
    pub confidence: u8,
    /// The best few library songs, for the review queue.
    pub candidates: Vec<String>,
}

impl Outcome {
    fn missing() -> Self {
        Outcome { status: Status::Missing, track_id: None, tier: None, confidence: 0, candidates: Vec::new() }
    }
}

/// The key an imported song is looked up by.
pub fn key_of(s: &SongIn) -> SongKey {
    let mut k = SongKey::from_names(&s.artist, &s.title, s.album.as_deref().unwrap_or(""), s.duration_ms.unwrap_or(0));
    k.isrc = s.isrc.as_deref().and_then(crate::tags::clean_isrc);
    k
}

/// One stable text key per song within a source: folded artist, title,
/// version notes and album.
pub fn song_key(s: &SongIn) -> String {
    let k = key_of(s);
    let artist = fold::fold_artist_as_written(&s.artist);
    format!("{artist}\u{1f}{}\u{1f}{}\u{1f}{}", k.title_fold, k.version_fold, k.album_fold)
}

/// Decides from the ranked candidates (best first, as `identity::index::lookup`
/// gives them).
pub fn decide(cands: &[Candidate], album_known: bool) -> Outcome {
    let Some(mut best) = cands.first() else { return Outcome::missing() };
    // The same song on the same album, only longer or shorter: an album's
    // pressings differ, and it's still the one they mean.
    let other_length = |c: &Candidate| c.same_album && c.matched.is_other_length();
    if best.matched.kind == MatchKind::OtherVersion
        && let Some(c) = cands.iter().find(|c| other_length(c))
    {
        best = c;
    }
    let ids: Vec<String> = cands.iter().take(MAX_CANDIDATES).map(|c| c.track_id.clone()).collect();
    let m = best.matched;
    let matched = |confidence| Outcome {
        status: Status::Matched,
        track_id: Some(best.track_id.clone()),
        tier: Some(m.tier),
        confidence,
        candidates: ids.clone(),
    };
    let unsure = || Outcome { status: Status::Unsure, track_id: None, tier: Some(m.tier), confidence: m.confidence, candidates: ids.clone() };
    if other_length(best) {
        return matched(m.confidence);
    }
    if m.kind == MatchKind::OtherVersion {
        return unsure();
    }
    match m.tier {
        Tier::Isrc | Tier::RecordingMbid | Tier::PlexTrackMbid | Tier::Fingerprint => matched(m.confidence),
        // Lengths agreed.
        Tier::Text if m.confidence >= 85 => matched(m.confidence),
        Tier::Text => {
            // Names only. Fine on the same album, or when there's only one
            // song it could be; several on other albums need a person.
            let same_recordings: Vec<&Candidate> = cands.iter().filter(|c| c.matched.kind == MatchKind::SameRecording).collect();
            let albums_differ = album_known && !best.same_album;
            if best.same_album || !album_known {
                matched(m.confidence)
            } else if same_recordings.len() == 1 && albums_differ {
                matched(m.confidence.saturating_sub(5))
            } else {
                unsure()
            }
        }
        Tier::TextOtherVersion => unsure(),
    }
}

/// Matches songs against the song index, once per distinct song.
pub struct Matcher<'a> {
    c: &'a Connection,
    ranks: HashMap<String, Rank>,
    seen: HashMap<String, Outcome>,
}

impl<'a> Matcher<'a> {
    pub fn new(c: &'a Connection, ranks: HashMap<String, Rank>) -> Self {
        Self { c, ranks, seen: HashMap::new() }
    }

    /// The library song a play or a list's song is.
    pub fn find(&mut self, s: &SongIn) -> AppResult<Outcome> {
        self.look(s, false)
    }

    /// [`Matcher::find`] for a song the user wants to have: a leak of it
    /// with a note saying so isn't the released song.
    pub fn find_released(&mut self, s: &SongIn) -> AppResult<Outcome> {
        self.look(s, true)
    }

    fn look(&mut self, s: &SongIn, released: bool) -> AppResult<Outcome> {
        let sk = format!("{}\u{1f}{}\u{1f}{released}", song_key(s), s.isrc.as_deref().unwrap_or(""));
        if let Some(o) = self.seen.get(&sk) {
            return Ok(o.clone());
        }
        let candidates = |s: &SongIn| -> AppResult<Vec<Candidate>> {
            let mut l = lookup_from(self.c, &key_of(s), Context::Single, &self.ranks, s.album.as_deref())?;
            l.retain(|c| !(released && c.leak));
            Ok(l)
        };
        let album_known = !key_of(s).album_fold.is_empty();
        let mut o = decide(&candidates(s)?, album_known);
        // "A, B" may be several artists or one name with a comma in it:
        // the whole name first, then the first of them.
        if o.status == Status::Missing
            && let Some(first) = first_of_several(&s.artist)
        {
            let one = SongIn { artist: first.to_string(), ..s.clone() };
            o = decide(&candidates(&one)?, album_known);
        }
        // Filed under another of the artists it credits. The title alone
        // isn't enough there: the length or the album has to agree too.
        for name in &s.also {
            if o.status != Status::Missing {
                break;
            }
            let mut l = candidates(&SongIn { artist: name.clone(), ..s.clone() })?;
            l.retain(|c| c.same_album || (c.matched.kind == MatchKind::SameRecording && c.matched.confidence >= 85));
            o = decide(&l, album_known);
        }
        self.seen.insert(sk, o.clone());
        Ok(o)
    }
}

/// The first artist of a field naming several ("A, B", "A; B"), or None
/// when it names one.
pub fn first_of_several(artist: &str) -> Option<&str> {
    let first = artist.split([';', ',']).next()?.trim();
    (!first.is_empty() && first.len() < artist.trim().len()).then_some(first)
}

/// Whether the library has an album with this title by this artist, or by
/// one of the others it's credited to.
pub fn album_found(c: &Connection, artist: &str, also: &[String], album: &str) -> AppResult<bool> {
    for a in std::iter::once(artist).chain(also.iter().map(String::as_str)) {
        if album_by(c, a, album)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether the library has anything at all under this album title by one of
/// these artists: a leak or an unfinished version counts too. For artists
/// whose own files are left alone, where the released album coming in beside
/// what's there is the user's call.
pub fn library_has<'a>(c: &Connection, artists: impl IntoIterator<Item = &'a str>, album: &str) -> AppResult<bool> {
    let t = fold::fold_album(album);
    if t.is_empty() {
        return Ok(false);
    }
    let mut st = c.prepare_cached("SELECT 1 FROM song_index WHERE artist_fold = ?1 AND album_fold = ?2 LIMIT 1")?;
    for a in artists {
        let a = fold::fold_artist(a);
        for name in std::iter::once(a.as_str()).chain(fold::filed_under(&a)) {
            if !name.is_empty() && st.exists(rusqlite::params![name, t])? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn album_by(c: &Connection, artist: &str, album: &str) -> AppResult<bool> {
    let a = fold::fold_artist(artist);
    let t = fold::fold_album(album);
    if t.is_empty() {
        return Ok(false);
    }
    let mut st = c.prepare_cached("SELECT 1 FROM song_index WHERE artist_fold = ?1 AND album_fold = ?2 AND unreleased = 0 LIMIT 1")?;
    if st.exists(rusqlite::params![a, t])? {
        return Ok(true);
    }
    match fold::filed_under(&a) {
        Some(member) => Ok(st.exists(rusqlite::params![member, t])?),
        None => Ok(false),
    }
}
