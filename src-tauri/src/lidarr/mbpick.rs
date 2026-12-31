//! Which MusicBrainz release group a request is for, with every guard.
//!
//! Lidarr only knows official MusicBrainz releases, and leaks often sit on
//! MusicBrainz as bootlegs, so the rules are strict:
//!
//! - at least one release in the group is official (bootleg, promo and
//!   pseudo-release only groups are refused)
//! - primary type Album, then EP, then Single
//! - credited to the artist alone (never Various Artists, never someone else)
//! - the earliest first release wins
//! - no secondary type (Compilation, Live...) unless asked for
//! - never a title that folds to the title of any album by that artist
//!   already in the library: released, unreleased builds, editions, albums
//!   with ARCHIVE_* tags or probably unreleased. Plex can merge two
//!   same-titled albums by one artist, which would mix a download into an
//!   unreleased build.
//!
//! MusicBrainz is asked through the shared one-a-second limiter with
//! Platter's user agent, and answers are cached for a week.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use rusqlite::Connection;
use serde::Serialize;
use serde_json::Value;
use url::Url;

use crate::artistinfo::http::InfoHttp;
use crate::artistinfo::is_mbid;
use crate::artistinfo::limit::Limiter;
use crate::db::DbHandle;
use crate::db::store::{kv_get, kv_set};
use crate::error::{AppError, AppResult};
use crate::identity::fold::{fold_album, fold_artist, fold_title};
use crate::share::matching::title_key;

pub const WS: &str = "https://musicbrainz.org/ws/2";
/// MusicBrainz's Various Artists.
pub const VARIOUS_ARTISTS: &str = "89ad4ac3-39f7-470e-963a-56509c546377";
/// How long a MusicBrainz answer is kept.
pub const CACHE_TTL: i64 = 7 * 24 * 3600;
/// Pages of an artist's releases read (100 each).
const MAX_PAGES: usize = 4;
/// Release groups looked up one by one for a song or album.
const MAX_LOOKUPS: usize = 4;

pub const MB_DOWN: &str = "MusicBrainz isn't answering right now. Try again in a minute.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreditArtist {
    pub id: String,
    pub name: String,
}

/// A release group as the rules see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Group {
    pub id: String,
    pub title: String,
    /// `album`, `ep`, `single`, `broadcast`, `other` (lower case).
    pub primary: Option<String>,
    pub secondary: Vec<String>,
    /// `YYYY`, `YYYY-MM` or `YYYY-MM-DD`; empty when unknown.
    pub first_release: String,
    /// Status of each release in the group (lower case).
    #[serde(skip)]
    pub statuses: Vec<String>,
    /// Who the group is credited to.
    #[serde(skip)]
    pub credit: Vec<CreditArtist>,
}

/// The artist a request is for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Want {
    pub name: String,
    pub mbid: Option<String>,
    /// Library artist id, when the request starts on an artist page.
    pub artist_id: Option<String>,
}

impl Want {
    pub fn fold(&self) -> String {
        fold_artist(&self.name)
    }
}

/// An album by the artist already in the library.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LibraryAlbum {
    /// The library album's id.
    pub id: String,
    pub title: String,
    /// Other names it goes by (its ARCHIVE_* group), checked as well.
    pub also: Vec<String>,
    pub unreleased: bool,
    /// The MusicBrainz release group Plex matched it to, when it did.
    pub mbid: Option<String>,
}

/// Why a release group can't be requested.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum Refusal {
    /// MusicBrainz has no release like it.
    NotFound,
    /// Only bootleg, promo or other unofficial releases.
    NotOfficial,
    /// Not an album, EP or single.
    NotAlbum,
    /// Credited to Various Artists.
    VariousArtists,
    /// Credited to someone else, or to the artist with others.
    OtherArtist,
    /// A compilation, live album or the like, not asked for.
    Secondary { types: Vec<String> },
    /// Has the title of an album already in the library.
    TitleClash { title: String, unreleased: bool },
    /// Upgrades: the album counts as unreleased.
    UnreleasedAlbum,
    /// The user limited the artist to chosen releases, and this isn't one.
    NotAllowed,
}

impl Refusal {
    pub fn message(&self) -> String {
        match self {
            Refusal::NotFound => "MusicBrainz doesn't have an official release for this, so Lidarr can't get it.".into(),
            Refusal::NotOfficial => "MusicBrainz lists this only as a bootleg or promo, not an official release. Platter never asks Lidarr for those.".into(),
            Refusal::NotAlbum => "This isn't an album, EP or single on MusicBrainz.".into(),
            Refusal::VariousArtists => "This is only on a various artists release. Platter only requests the artist's own releases.".into(),
            Refusal::OtherArtist => "MusicBrainz credits this release to someone else, so Platter won't request it for this artist.".into(),
            Refusal::Secondary { types } => format!("This is only on a {} release.", types.join(" / ").to_lowercase()),
            Refusal::TitleClash { title, unreleased: true } => format!(
                "It has the same title as \"{title}\", an unreleased album already in your library. The two could get mixed together, so it can't be requested."
            ),
            Refusal::UnreleasedAlbum => "This album counts as unreleased, so Platter won't look for another copy of it.".into(),
            Refusal::NotAllowed => "You've limited this artist to chosen releases in Platter, and this isn't one of them.".into(),
            Refusal::TitleClash { title, unreleased: false } => {
                format!("It has the same title as \"{title}\", already in your library. The two could get mixed together, so it can't be requested.")
            }
        }
    }

    fn into_error(self) -> AppError {
        AppError::Invalid(self.message())
    }
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or_default().to_string()
}

fn lower_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(|x| x.to_ascii_lowercase()).collect())
        .unwrap_or_default()
}

fn credit(v: Option<&Value>) -> Vec<CreditArtist> {
    v.and_then(Value::as_array)
        .map(|cs| {
            cs.iter()
                .map(|c| {
                    let a = c.get("artist");
                    CreditArtist {
                        id: a.map(|a| s(a, "id")).unwrap_or_default().to_ascii_lowercase(),
                        name: a.map(|a| s(a, "name")).filter(|n| !n.is_empty()).unwrap_or_else(|| s(c, "name")),
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn opt_lower(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_ascii_lowercase).filter(|x| !x.is_empty())
}

/// `GET /release-group/{id}?inc=artist-credits+releases`.
pub fn parse_group(v: &Value) -> Option<Group> {
    let id = s(v, "id").to_ascii_lowercase();
    if !is_mbid(&id) {
        return None;
    }
    let statuses = v
        .get("releases")
        .and_then(Value::as_array)
        .map(|rs| rs.iter().map(|r| s(r, "status").to_ascii_lowercase()).collect())
        .unwrap_or_default();
    Some(Group {
        id,
        title: s(v, "title"),
        primary: opt_lower(v, "primary-type"),
        secondary: lower_list(v.get("secondary-types")),
        first_release: s(v, "first-release-date"),
        statuses,
        credit: credit(v.get("artist-credit")),
    })
}

/// Releases browsed by artist (`inc=release-groups+artist-credits`), folded
/// into their release groups. Each group takes its credit from an official
/// release.
pub fn groups_from_releases(v: &Value, into: &mut BTreeMap<String, Group>) {
    for r in v.get("releases").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
        let Some(rg) = r.get("release-group") else { continue };
        let id = s(rg, "id").to_ascii_lowercase();
        if !is_mbid(&id) {
            continue;
        }
        let status = s(r, "status").to_ascii_lowercase();
        let rel_credit = credit(r.get("artist-credit"));
        let g = into.entry(id.clone()).or_insert_with(|| Group {
            id,
            title: s(rg, "title"),
            primary: opt_lower(rg, "primary-type"),
            secondary: lower_list(rg.get("secondary-types")),
            first_release: s(rg, "first-release-date"),
            statuses: Vec::new(),
            credit: Vec::new(),
        });
        // The first official release's credit, else any release's.
        let had_official = g.statuses.iter().any(|x| x == "official");
        if g.credit.is_empty() || (status == "official" && !had_official) {
            g.credit = rel_credit;
        }
        g.statuses.push(status);
    }
}

fn type_rank(primary: Option<&str>) -> Option<u8> {
    match primary {
        Some("album") => Some(0),
        Some("ep") => Some(1),
        Some("single") => Some(2),
        _ => None,
    }
}

fn date_key(d: &str) -> String {
    if d.trim().is_empty() { "9999".into() } else { d.trim().to_string() }
}

/// Sort key: Album before EP before Single, groups without a secondary
/// type first, then the earliest.
fn rank(g: &Group) -> (u8, bool, String) {
    (type_rank(g.primary.as_deref()).unwrap_or(9), !g.secondary.is_empty(), date_key(&g.first_release))
}

/// The title with every bracketed part and every " - " part taken off,
/// whatever they say ("Record (Build 2)" and "Record - Sessions" are
/// "record").
fn base_title(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    let mut depth = 0usize;
    for ch in t.chars() {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    let dashed = out.replace(['\u{2013}', '\u{2014}'], "-");
    fold_album(dashed.split(" - ").next().unwrap_or_default())
}

/// Folded forms a title is compared by: two titles clash when any form
/// matches (stricter together than any one).
fn title_forms(t: &str) -> [String; 3] {
    [fold_album(t), title_key(t), base_title(t)]
}

/// The title after a "Presents ...:" style lead-in (the part after the last
/// colon), folded; empty when there's no colon or nothing after it.
fn colon_tail(t: &str) -> String {
    match t.rsplit_once(':') {
        Some((head, tail)) if !head.trim().is_empty() => fold_album(tail),
        _ => String::new(),
    }
}

/// The library album a title clashes with.
pub fn clash<'a>(title: &str, library: &'a [LibraryAlbum]) -> Option<&'a LibraryAlbum> {
    let want = title_forms(title);
    if want.iter().all(String::is_empty) {
        return None;
    }
    let want_tail = colon_tail(title);
    let hit = |t: &str| {
        let have = title_forms(t);
        if want.iter().zip(have.iter()).any(|(a, b)| !a.is_empty() && a == b) {
            return true;
        }
        // "Northlight Presents: Long Summer" is "Long Summer".
        let have_tail = colon_tail(t);
        (!want_tail.is_empty() && (want_tail == have[0] || want_tail == have_tail)) || (!have_tail.is_empty() && have_tail == want[0])
    };
    // An unreleased match is the one worth naming.
    let mut found: Option<&LibraryAlbum> = None;
    for a in library {
        if hit(&a.title) || a.also.iter().any(|t| hit(t)) {
            if a.unreleased {
                return Some(a);
            }
            found.get_or_insert(a);
        }
    }
    found
}

/// Whether the group passes every rule.
pub fn vet(g: &Group, want: &Want, library: &[LibraryAlbum], allow_secondary: bool) -> Result<(), Refusal> {
    vet_as(g, want, library, allow_secondary, false)
}

/// [`vet`] for a followed artist's new release: one they lead together
/// with others ("Artist & Friend") passes too. Lidarr files it under the
/// first artist credited, so it lands with the rest of theirs.
pub fn vet_lead(g: &Group, want: &Want, library: &[LibraryAlbum]) -> Result<(), Refusal> {
    vet_as(g, want, library, false, true)
}

fn vet_as(g: &Group, want: &Want, library: &[LibraryAlbum], allow_secondary: bool, lead: bool) -> Result<(), Refusal> {
    if !g.statuses.iter().any(|x| x == "official") {
        return Err(Refusal::NotOfficial);
    }
    if type_rank(g.primary.as_deref()).is_none() {
        return Err(Refusal::NotAlbum);
    }
    if g.credit.iter().any(|c| c.id == VARIOUS_ARTISTS) || g.credit.iter().any(|c| fold_artist(&c.name).is_empty()) {
        return Err(Refusal::VariousArtists);
    }
    let is_want = |c: &CreditArtist| match want.mbid.as_deref().filter(|m| is_mbid(m)) {
        Some(m) => c.id.eq_ignore_ascii_case(m),
        None => !want.fold().is_empty() && fold_artist(&c.name) == want.fold(),
    };
    let alone = match g.credit.as_slice() {
        [only] => is_want(only),
        [first, ..] if lead => is_want(first),
        _ => false,
    };
    if !alone {
        return Err(Refusal::OtherArtist);
    }
    if !allow_secondary && !g.secondary.is_empty() {
        return Err(Refusal::Secondary { types: g.secondary.clone() });
    }
    // The same release group Plex matched an album to is that album, whatever it's called.
    if let Some(a) = library.iter().find(|a| a.mbid.as_deref().is_some_and(|m| m.eq_ignore_ascii_case(&g.id))) {
        return Err(Refusal::TitleClash { title: a.title.clone(), unreleased: a.unreleased });
    }
    if let Some(a) = clash(&g.title, library) {
        return Err(Refusal::TitleClash { title: a.title.clone(), unreleased: a.unreleased });
    }
    Ok(())
}

/// Whether a group may be asked for as the better copy of library album
/// `album_id`, which the user has confirmed is that release group. The
/// title-clash guard doesn't apply (the user said which release it is, and
/// each file is proven before a swap); everything else does, secondary
/// types included. The album must have released songs.
pub fn vet_upgrade(g: &Group, want: &Want, library: &[LibraryAlbum], album_id: &str) -> Result<(), Refusal> {
    let target = library.iter().find(|a| a.id == album_id).ok_or(Refusal::NotFound)?;
    if target.unreleased {
        return Err(Refusal::UnreleasedAlbum);
    }
    vet(g, want, &[], false)
}

/// The best group that passes, else why the best-ranked one doesn't.
pub fn pick(groups: Vec<Group>, want: &Want, library: &[LibraryAlbum], allow_secondary: bool) -> Result<Group, Refusal> {
    pick_with(groups, |g| vet(g, want, library, allow_secondary))
}

fn pick_with(mut groups: Vec<Group>, vet: impl Fn(&Group) -> Result<(), Refusal>) -> Result<Group, Refusal> {
    groups.sort_by_key(rank);
    let mut first_refusal: Option<Refusal> = None;
    for g in groups {
        match vet(&g) {
            Ok(()) => return Ok(g),
            Err(r) => {
                // A title clash is the answer that matters most.
                let clash_now = matches!(r, Refusal::TitleClash { .. });
                if first_refusal.is_none() || clash_now && !matches!(first_refusal, Some(Refusal::TitleClash { .. })) {
                    first_refusal = Some(r);
                }
            }
        }
    }
    Err(first_refusal.unwrap_or(Refusal::NotFound))
}

/// The artist's official albums and EPs the library lacks, oldest first.
/// Anything whose title matches a library album is left out (so nothing
/// that shares a name with an unreleased build is ever offered).
pub fn missing(groups: Vec<Group>, want: &Want, library: &[LibraryAlbum]) -> Vec<Group> {
    let mut out: Vec<Group> = groups
        .into_iter()
        .filter(|g| matches!(g.primary.as_deref(), Some("album") | Some("ep")))
        .filter(|g| vet(g, want, library, false).is_ok())
        .collect();
    out.sort_by_key(|g| (date_key(&g.first_release), g.title.to_lowercase()));
    out
}

/// The discography sections releases sort into, in page order (the same ids
/// as the library's own sections).
pub const RELEASE_SECTIONS: [&str; 8] = ["albums", "singlesEps", "compilations", "live", "soundtracks", "remixes", "mixtapes", "demos"];

/// The section a release group shows in: albums, singles and EPs, then one
/// per secondary type (a compilation of live songs is a compilation). Spoken
/// word, interviews, audiobooks and field recordings have none.
pub fn release_section(g: &Group) -> Option<&'static str> {
    type_rank(g.primary.as_deref())?;
    if g.secondary.is_empty() {
        return Some(if g.primary.as_deref() == Some("album") { "albums" } else { "singlesEps" });
    }
    let has = |k: &str| g.secondary.iter().any(|s| s == k);
    [
        ("compilation", "compilations"),
        ("dj-mix", "compilations"),
        ("live", "live"),
        ("soundtrack", "soundtracks"),
        ("remix", "remixes"),
        ("mixtape/street", "mixtapes"),
        ("demo", "demos"),
    ]
    .into_iter()
    .find(|(k, _)| has(k))
    .map(|(_, s)| s)
}

/// The section a release group shows in when "Get albums" kinds are
/// `kinds` (`studio`, `ep`, `live`, `compilation`): albums with `studio`,
/// singles and EPs with `ep`, live albums with `live`, compilations with
/// `compilation`. Soundtracks, remixes and the like never show.
pub fn wanted_section(g: &Group, kinds: &[String]) -> Option<&'static str> {
    let section = release_section(g)?;
    let kind = match section {
        "albums" => "studio",
        "singlesEps" => "ep",
        "live" => "live",
        "compilations" => "compilation",
        _ => return None,
    };
    kinds.iter().any(|k| k == kind).then_some(section)
}

/// One release the library lacks, with its section and, when a request
/// would be refused (a live album or a compilation isn't asked for on its
/// own), why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingGroup {
    pub group: Group,
    pub section: &'static str,
    pub refusal: Option<Refusal>,
}

/// The artist's official releases of the "Get albums" `kinds` that the
/// library lacks, oldest first. Anything whose title matches a library
/// album is left out, as are other artists' releases and bootlegs.
pub fn missing_in(groups: Vec<Group>, want: &Want, library: &[LibraryAlbum], kinds: &[String]) -> Vec<MissingGroup> {
    let mut out: Vec<MissingGroup> = groups
        .into_iter()
        .filter_map(|g| {
            let section = wanted_section(&g, kinds)?;
            if vet(&g, want, library, true).is_err() {
                return None;
            }
            let refusal = vet(&g, want, library, false).err();
            Some(MissingGroup { group: g, section, refusal })
        })
        .collect();
    out.sort_by_key(|m| (date_key(&m.group.first_release), m.group.title.to_lowercase()));
    out
}

// ---------------------------------------------------------------- the library

/// Albums by the artist in the library: by library artist id, and by
/// folded artist name (the same artist on another server or spelled
/// another way).
///
/// Whether each counts as unreleased follows the archive's rule with the
/// user's marks: an album marked unreleased (or released) counts that way,
/// and an album holding any song that counts as unreleased (its own mark,
/// or its file's ARCHIVE_VERSION) counts as unreleased too.
pub fn library_albums(c: &Connection, artist_id: Option<&str>, artist_name: &str) -> AppResult<Vec<LibraryAlbum>> {
    use crate::db::release::{album_unreleased, track_unreleased};
    let want = fold_artist(artist_name);
    let mut st = c.prepare(
        "SELECT al.id, al.title, al.artist_id, al.artist_title, al.format, al.subformats, at.version, at.grp, al.matched, al.studio, mc.found, al.mbid
         FROM albums al
         LEFT JOIN album_tags at ON at.album_id = al.id
         LEFT JOIN album_mb_check mc ON mc.album_id = al.id",
    )?;
    let rows = st.query_map([], |r| {
        Ok((
            (r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?),
            r.get::<_, Option<String>>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, Option<String>>(7)?,
            r.get::<_, Option<bool>>(8)?,
            r.get::<_, Option<String>>(9)?,
            r.get::<_, Option<bool>>(10)?,
            r.get::<_, Option<String>>(11)?,
        ))
    })?;
    let mut songs = c.prepare_cached("SELECT t.id, ft.version FROM tracks t LEFT JOIN file_tags ft ON ft.part_key = t.part_key WHERE t.album_id = ?1")?;
    let mut out = Vec::new();
    for row in rows {
        let ((id, title, aid, artist), format, subs, version, grp, matched, studio, mb, mbid) = row?;
        let ours = artist_id.is_some_and(|a| a == aid) || (!want.is_empty() && fold_artist(&artist) == want);
        if !ours {
            continue;
        }
        let subs: Vec<String> = subs.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        let (format, studio, version) = (format.as_deref(), studio.as_deref(), version.as_deref());
        let mut unreleased = album_unreleased(&id, format, &subs, matched, studio, version, mb);
        if !unreleased {
            let list = songs.query_map([&id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))?;
            for song in list {
                let (tid, file_version) = song?;
                let v = file_version.as_deref().filter(|v| !v.trim().is_empty()).or(version);
                if track_unreleased(&tid, &id, format, &subs, matched, studio, v, mb) {
                    unreleased = true;
                    break;
                }
            }
        }
        let mbid = mbid.map(|m| m.trim().to_ascii_lowercase()).filter(|m| is_mbid(m));
        out.push(LibraryAlbum { id, title, also: grp.into_iter().filter(|g| !g.trim().is_empty()).collect(), unreleased, mbid });
    }
    Ok(out)
}

/// The songs the library holds as plain releases by an artist: title key
/// and the album. Demos, leaks and other unreleased copies don't count.
fn plain_songs(c: &Connection, artist_id: &str) -> AppResult<Vec<(String, String)>> {
    use crate::db::release::track_unreleased;
    let mut st = c.prepare_cached(
        "SELECT t.id, t.title, al.id, al.title, al.format, al.subformats, al.matched, al.studio, coalesce(nullif(trim(ft.version), ''), at.version), mc.found
         FROM tracks t JOIN albums al ON al.id = t.album_id
         LEFT JOIN file_tags ft ON ft.part_key = t.part_key
         LEFT JOIN album_tags at ON at.album_id = al.id
         LEFT JOIN album_mb_check mc ON mc.album_id = al.id
         WHERE t.artist_id = ?1",
    )?;
    let mut rows = st.query([artist_id])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let subs: Vec<String> = r.get::<_, Option<String>>(5)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        let (track, album): (String, String) = (r.get(0)?, r.get(2)?);
        let (format, studio, version): (Option<String>, Option<String>, Option<String>) = (r.get(4)?, r.get(7)?, r.get(8)?);
        if !track_unreleased(&track, &album, format.as_deref(), &subs, r.get(6)?, studio.as_deref(), version.as_deref(), r.get(9)?) {
            out.push((title_key(&r.get::<_, String>(1)?), r.get(3)?));
        }
    }
    Ok(out)
}

/// The album a song is on, when the library holds it as a plain release by
/// any of these artists (ids and names): under their own name, another name
/// of theirs, or credited with others.
pub fn held_song(c: &Connection, artist_ids: &[String], names: &[String], title: &str) -> AppResult<Option<String>> {
    let want = title_key(title);
    if want.is_empty() {
        return Ok(None);
    }
    for id in artist_ids {
        if let Some((_, album)) = plain_songs(c, id)?.into_iter().find(|(k, _)| *k == want) {
            return Ok(Some(album));
        }
    }
    for n in names {
        if let Some(track) = crate::identity::index::holds_official(c, n, title, "")? {
            return Ok(Some(c.query_row("SELECT album_title FROM tracks WHERE id = ?1", [track], |r| r.get(0))?));
        }
    }
    Ok(None)
}

/// Every song held as a plain release by an artist, by title key.
pub fn held_songs(c: &Connection, artist_id: &str) -> AppResult<Vec<String>> {
    let keys: std::collections::BTreeSet<String> = plain_songs(c, artist_id)?.into_iter().map(|(k, _)| k).filter(|k| !k.is_empty()).collect();
    Ok(keys.into_iter().collect())
}

// ---------------------------------------------------------------- MusicBrainz

/// How long a search waits for a busy MusicBrainz before it says so.
pub const SEARCH_PATIENCE: std::time::Duration = std::time::Duration::from_secs(8);
/// The wait before asking again when MusicBrainz didn't answer at all.
const SEARCH_RETRY_GAP: std::time::Duration = std::time::Duration::from_secs(1);

/// A search (`?query=`) rather than a lookup of one thing by id.
fn is_search(url: &str) -> bool {
    url.contains("?query=")
}

/// A GET to MusicBrainz's web service: `Ok(None)` when it has no such thing.
#[async_trait]
pub trait MbGet: Send + Sync {
    async fn get(&self, url: &str) -> AppResult<Option<Value>>;
}

/// The real one: paced by the shared limiter, cached in the local store.
pub struct MbCached {
    pub http: Arc<dyn InfoHttp>,
    pub limiter: Arc<Limiter>,
    pub db: DbHandle,
    pub clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    /// How long an answer is kept (seconds): [`CACHE_TTL`] for requests,
    /// shorter for the release radar's daily look.
    pub ttl: i64,
    /// Someone is waiting on its searches (the Search page): a busy answer
    /// is worth one more ask after a short wait. Background work (requests,
    /// the radar) tries again later on its own and never holds things up.
    pub waited_on: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Cached {
    at: i64,
    body: Option<Value>,
}

#[async_trait]
impl MbGet for MbCached {
    async fn get(&self, url: &str) -> AppResult<Option<Value>> {
        let key = format!("lidarr.mb:{url}");
        let now = (self.clock)();
        let k = key.clone();
        let hit: Option<Cached> = self.db.read_async(move |c| kv_get(c, &k)).await.ok().flatten().and_then(|s| serde_json::from_str(&s).ok());
        if let Some(h) = &hit
            && now - h.at < self.ttl
        {
            return Ok(h.body.clone());
        }
        let mut tried_again = false;
        let fresh = loop {
            let why = match self.limiter.get(self.http.as_ref(), url, &[]).await {
                Ok(r) if r.ok() => break Some(r.json::<Value>().map_err(|_| AppError::Network(MB_DOWN.into()))?),
                Ok(r) if r.status == 404 || r.status == 400 => break None,
                Ok(r) => format!("answered {}", r.status),
                Err(e) => e.to_string(),
            };
            // Busy or unreachable: an old answer is better than none.
            if let Some(h) = hit {
                tracing::debug!("musicbrainz {why}; using the answer kept from before");
                return Ok(h.body);
            }
            // Someone is waiting on a search, and MusicBrainz's search
            // servers are often busy for a moment: wait out a short pause
            // and ask once more.
            let wait = self.limiter.paused_for().unwrap_or(SEARCH_RETRY_GAP);
            if self.waited_on && is_search(url) && !tried_again && wait <= SEARCH_PATIENCE {
                tracing::info!(ms = wait.as_millis() as u64, "musicbrainz search {why}; asking again");
                tried_again = true;
                tokio::time::sleep(wait).await;
                continue;
            }
            tracing::warn!(search = is_search(url), "musicbrainz {why}");
            return Err(AppError::Network(MB_DOWN.into()));
        };
        let json = serde_json::to_string(&Cached { at: now, body: fresh.clone() }).unwrap_or_default();
        let _ = self.db.write_async(move |c| kv_set(c, &key, &json)).await;
        Ok(fresh)
    }
}

fn phrase(t: &str) -> String {
    let mut out = String::from("\"");
    for ch in t.trim().chars() {
        if ch == '"' || ch == '\\' {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

pub fn group_url(rgid: &str) -> String {
    format!("{WS}/release-group/{rgid}?inc=artist-credits+releases&fmt=json")
}

pub fn artist_releases_url(mbid: &str, offset: usize) -> String {
    let mut u = Url::parse(&format!("{WS}/release")).expect("static url");
    u.query_pairs_mut()
        .append_pair("artist", mbid)
        .append_pair("status", "official")
        .append_pair("type", "album|ep|single")
        .append_pair("inc", "release-groups+artist-credits")
        .append_pair("limit", "100")
        .append_pair("offset", &offset.to_string())
        .append_pair("fmt", "json");
    u.into()
}

pub fn group_search_url(artist: &str, title: &str) -> String {
    let mut u = Url::parse(&format!("{WS}/release-group")).expect("static url");
    let t = title_key(title);
    let t = if t.is_empty() { title.trim().to_string() } else { t };
    u.query_pairs_mut()
        .append_pair("query", &format!("releasegroup:{} AND artist:{}", phrase(&t), phrase(artist)))
        .append_pair("limit", "15")
        .append_pair("fmt", "json");
    u.into()
}

pub fn recording_search_url(artist: &str, title: &str, isrc: Option<&str>) -> String {
    let mut u = Url::parse(&format!("{WS}/recording")).expect("static url");
    let q = match isrc.map(str::trim).filter(|i| i.len() == 12 && i.chars().all(|c| c.is_ascii_alphanumeric())) {
        Some(i) => format!("isrc:{}", i.to_ascii_uppercase()),
        None => format!("recording:{} AND artist:{}", phrase(&fold_title(title).title), phrase(artist)),
    };
    u.query_pairs_mut().append_pair("query", &q).append_pair("limit", "10").append_pair("fmt", "json");
    u.into()
}

pub fn artist_search_url(name: &str) -> String {
    crate::artistinfo::musicbrainz::search_url(name)
}

/// Release group ids a search for a song points at, best first.
pub fn groups_of_recordings(v: &Value, want: &Want, title: &str, by_isrc: bool) -> Vec<String> {
    let want_title = fold_title(title).title;
    let mut seen: BTreeMap<String, (u8, bool, String)> = BTreeMap::new();
    for rec in v.get("recordings").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
        if !by_isrc {
            let score = rec.get("score").and_then(Value::as_u64).unwrap_or(0);
            let same_title = fold_title(&s(rec, "title")).title == want_title;
            let same_artist = credit(rec.get("artist-credit")).first().is_some_and(|c| fold_artist(&c.name) == want.fold());
            if score < 90 || !same_title || !same_artist {
                continue;
            }
        }
        for r in rec.get("releases").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
            let Some(rg) = r.get("release-group") else { continue };
            let id = s(rg, "id").to_ascii_lowercase();
            let Some(t) = type_rank(opt_lower(rg, "primary-type").as_deref()) else { continue };
            if !is_mbid(&id) {
                continue;
            }
            let key = (t, !lower_list(rg.get("secondary-types")).is_empty(), date_key(&s(r, "date")));
            let e = seen.entry(id).or_insert(key.clone());
            if key < *e {
                *e = key;
            }
        }
    }
    let mut ids: Vec<(String, (u8, bool, String))> = seen.into_iter().collect();
    ids.sort_by(|a, b| a.1.cmp(&b.1));
    ids.into_iter().map(|(id, _)| id).collect()
}

/// Release group ids a search for an album points at (same folded title).
pub fn groups_of_search(v: &Value, title: &str) -> Vec<String> {
    let want = title_forms(title);
    let mut out: Vec<(String, (u8, bool, String))> = Vec::new();
    for rg in v.get("release-groups").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
        let id = s(rg, "id").to_ascii_lowercase();
        let have = title_forms(&s(rg, "title"));
        let same = want.iter().zip(have.iter()).any(|(a, b)| !a.is_empty() && a == b);
        if !is_mbid(&id) || !same {
            continue;
        }
        let key = (
            type_rank(opt_lower(rg, "primary-type").as_deref()).unwrap_or(9),
            !lower_list(rg.get("secondary-types")).is_empty(),
            date_key(&s(rg, "first-release-date")),
        );
        out.push((id, key));
    }
    out.sort_by(|a, b| a.1.cmp(&b.1));
    out.into_iter().map(|(id, _)| id).collect()
}

/// The picker over MusicBrainz.
#[derive(Clone)]
pub struct Picker {
    pub mb: Arc<dyn MbGet>,
}

/// What a pick found, or why there's nothing to request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Picked {
    pub group: Option<Group>,
    pub artist: String,
    /// Why there's nothing to request.
    pub refusal: Option<Refusal>,
    pub reason: Option<String>,
}

impl Picked {
    fn from(r: Result<Group, Refusal>, artist: &str) -> Self {
        match r {
            Ok(g) => Picked { group: Some(g), artist: artist.to_string(), refusal: None, reason: None },
            Err(e) => Picked { group: None, artist: artist.to_string(), reason: Some(e.message()), refusal: Some(e) },
        }
    }
}

impl Picker {
    pub async fn group(&self, rgid: &str) -> AppResult<Option<Group>> {
        if !is_mbid(rgid) {
            return Ok(None);
        }
        Ok(self.mb.get(&group_url(&rgid.to_ascii_lowercase())).await?.as_ref().and_then(parse_group))
    }

    /// The artist's MusicBrainz id by an exact name match.
    pub async fn artist_mbid(&self, name: &str) -> AppResult<Option<String>> {
        if name.trim().is_empty() {
            return Ok(None);
        }
        Ok(self.mb.get(&artist_search_url(name)).await?.and_then(|v| crate::artistinfo::musicbrainz::pick(&v, name)))
    }

    /// Every release group with an official release credited to the artist.
    pub async fn artist_groups(&self, mbid: &str) -> AppResult<Vec<Group>> {
        let mut all = BTreeMap::new();
        for page in 0..MAX_PAGES {
            let Some(v) = self.mb.get(&artist_releases_url(mbid, page * 100)).await? else { break };
            let n = v.get("releases").and_then(Value::as_array).map_or(0, Vec::len);
            groups_from_releases(&v, &mut all);
            let total = v.get("release-count").and_then(Value::as_u64).unwrap_or(0) as usize;
            if n < 100 || (page + 1) * 100 >= total {
                break;
            }
        }
        Ok(all.into_values().collect())
    }

    async fn lookup_all(&self, ids: Vec<String>) -> AppResult<Vec<Group>> {
        let mut out = Vec::new();
        for id in ids.into_iter().take(MAX_LOOKUPS) {
            if let Some(g) = self.group(&id).await? {
                out.push(g);
            }
        }
        Ok(out)
    }

    /// An album by its artist and title.
    pub async fn pick_album(&self, want: &Want, title: &str, library: &[LibraryAlbum]) -> AppResult<Picked> {
        let Some(v) = self.mb.get(&group_search_url(&want.name, title)).await? else {
            return Ok(Picked::from(Err(Refusal::NotFound), &want.name));
        };
        let groups = self.lookup_all(groups_of_search(&v, title)).await?;
        // Only studio releases: Lidarr grabs one release of the group, and a
        // live or compilation group's releases vary too much to trust.
        Ok(Picked::from(pick(groups, want, library, false), &want.name))
    }

    /// The album a song should come from.
    pub async fn pick_song(&self, want: &Want, title: &str, isrc: Option<&str>, library: &[LibraryAlbum]) -> AppResult<Picked> {
        let url = recording_search_url(&want.name, title, isrc);
        let by_isrc = url.contains("isrc%3A");
        let Some(v) = self.mb.get(&url).await? else { return Ok(Picked::from(Err(Refusal::NotFound), &want.name)) };
        let groups = self.lookup_all(groups_of_recordings(&v, want, title, by_isrc)).await?;
        Ok(Picked::from(pick(groups, want, library, false), &want.name))
    }

    /// Release groups a library album could be, for the user to confirm one:
    /// every official studio group by the artist with the album's title, each
    /// with its official tracklist.
    pub async fn upgrade_candidates(&self, want: &Want, title: &str) -> AppResult<Vec<Candidate>> {
        let Some(v) = self.mb.get(&group_search_url(&want.name, title)).await? else { return Ok(Vec::new()) };
        let groups = self.lookup_all(groups_of_search(&v, title)).await?;
        let mut out = Vec::new();
        for g in groups.into_iter().filter(|g| vet(g, want, &[], false).is_ok()) {
            let tracks = self.tracklist(&g.id).await?;
            out.push(Candidate { group: g, tracks });
        }
        out.sort_by_key(|c| rank(&c.group));
        Ok(out)
    }

    /// The tracklist of a group's first official release (not withdrawn or cancelled).
    pub async fn tracklist(&self, rgid: &str) -> AppResult<Vec<ListedTrack>> {
        Ok(self.mb.get(&tracklist_url(rgid)).await?.map(|v| parse_tracklist(&v)).unwrap_or_default())
    }

    /// [`Self::vet_group`] for an upgrade of `album_id`.
    pub async fn vet_upgrade_group(&self, rgid: &str, want: &Want, library: &[LibraryAlbum], album_id: &str) -> AppResult<Group> {
        let g = self.group(rgid).await?.ok_or_else(|| Refusal::NotFound.into_error())?;
        vet_upgrade(&g, want, library, album_id).map_err(Refusal::into_error)?;
        Ok(g)
    }

    /// Check a release group again right before a request.
    pub async fn vet_group(&self, rgid: &str, want: &Want, library: &[LibraryAlbum]) -> AppResult<Group> {
        let g = self.group(rgid).await?.ok_or_else(|| Refusal::NotFound.into_error())?;
        vet(&g, want, library, false).map_err(Refusal::into_error)?;
        Ok(g)
    }

    /// [`Self::vet_group`] for a followed artist's new release ([`vet_lead`]).
    pub async fn vet_group_lead(&self, rgid: &str, want: &Want, library: &[LibraryAlbum]) -> AppResult<Group> {
        let g = self.group(rgid).await?.ok_or_else(|| Refusal::NotFound.into_error())?;
        vet_lead(&g, want, library).map_err(Refusal::into_error)?;
        Ok(g)
    }
}

/// A release group a library album could be, with its tracklist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub group: Group,
    pub tracks: Vec<ListedTrack>,
}

/// One track of a release's tracklist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListedTrack {
    pub disc: u32,
    pub position: u32,
    pub title: String,
    pub length_ms: Option<u64>,
}

pub fn tracklist_url(rgid: &str) -> String {
    format!("{WS}/release?release-group={}&status=official&inc=recordings&limit=25&fmt=json", rgid.to_ascii_lowercase())
}

/// The earliest official release's tracks (`/release?release-group=&inc=recordings`).
pub fn parse_tracklist(v: &Value) -> Vec<ListedTrack> {
    let releases = v.get("releases").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let release = releases
        .iter()
        .filter(|r| s(r, "status").eq_ignore_ascii_case("official"))
        .min_by_key(|r| date_key(&s(r, "date")));
    let Some(r) = release else { return Vec::new() };
    let mut out = Vec::new();
    for (d, m) in r.get("media").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]).iter().enumerate() {
        let disc = m.get("position").and_then(Value::as_u64).unwrap_or(d as u64 + 1) as u32;
        for t in m.get("tracks").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
            out.push(ListedTrack {
                disc,
                position: t.get("position").and_then(Value::as_u64).unwrap_or(0) as u32,
                title: s(t, "title"),
                length_ms: t.get("length").and_then(Value::as_u64),
            });
        }
    }
    out
}

#[cfg(test)]
#[path = "mbpick_tests.rs"]
pub(crate) mod tests;
