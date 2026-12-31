//! The song index: every synced song, on every included server, under its
//! folded artist and title (`song_index`).
//!
//! A song has one row per artist name it goes by: its own artist, the album
//! artist when that differs, and each artist when its own line credits
//! several ("A, B"). [`rebuild`] runs after each library sync
//! and [`refresh_artists`] after file tags change, for just the artists
//! whose songs were read. [`lookup`] finds the candidates for a [`SongKey`]
//! through the indexes on ids and on (artist, title), then ranks them with
//! [`compare`](super::compare).

use std::collections::HashMap;

use rusqlite::{Connection, ToSql, params, params_from_iter};

use super::{Context, Match, SongKey, compare, fold};
use crate::db::merge::{Rank, quality};
use crate::db::release::track_unreleased;
use crate::error::AppResult;

/// What an album says about its songs' release status.
struct AlbumInfo {
    format: Option<String>,
    subformats: Vec<String>,
    matched: Option<bool>,
    studio: Option<String>,
    mb_found: Option<bool>,
    version: Option<String>,
}

const SOURCE: &str = "SELECT t.id, t.title, t.artist_id, t.artist_title, t.track_artist, t.album_title, t.duration_ms,
            t.mbid, f.isrc, f.recording_mbid, coalesce(f.version, f.release), t.album_id,
            al.format, al.subformats, al.matched, al.studio, mc.found, coalesce(at.version, at.release), al.id IS NOT NULL, si.recording_mbid
     FROM tracks t
     LEFT JOIN file_tags f ON f.part_key = t.part_key AND f.status = 'ok'
     LEFT JOIN albums al ON al.id = t.album_id
     LEFT JOIN album_mb_check mc ON mc.album_id = t.album_id
     LEFT JOIN album_tags at ON at.album_id = t.album_id
     LEFT JOIN sound_ids si ON si.track_id = t.id AND si.part_key = t.part_key AND si.status = 'ok'";

/// Adds the rows of the songs `SOURCE` + `filter` selects.
fn insert(c: &Connection, filter: &str, args: &[&dyn ToSql]) -> AppResult<usize> {
    let mut st = c.prepare(&format!("{SOURCE} {filter}"))?;
    let mut ins = c.prepare_cached(
        "INSERT OR REPLACE INTO song_index
             (track_id, artist_fold, title_fold, version_fold, album_fold, artist_id, duration_ms,
              isrc, recording_mbid, plex_mbid, unreleased, sound_mbid)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
    )?;
    let mut albums: HashMap<String, AlbumInfo> = HashMap::new();
    let mut folded_albums: HashMap<String, String> = HashMap::new();
    let mut lines: HashMap<String, Vec<String>> = HashMap::new();
    let mut known: Option<std::collections::HashSet<String>> = None;
    let mut rows = st.query(params_from_iter(args.iter()))?;
    let mut n = 0;
    while let Some(r) = rows.next()? {
        let id: String = r.get(0)?;
        let title: String = r.get(1)?;
        let artist_id: String = r.get(2)?;
        let album_artist: String = r.get(3)?;
        let own_artist: Option<String> = r.get(4)?;
        let album_title: String = r.get(5)?;
        let duration = r.get::<_, i64>(6)?.max(0);
        let plex_mbid: Option<String> = r.get(7)?;
        let isrc: Option<String> = r.get(8)?;
        let rec: Option<String> = r.get(9)?;
        let file_version: Option<String> = r.get(10)?;
        let album_id: String = r.get(11)?;
        let sound: Option<String> = r.get(19)?;
        if !albums.contains_key(&album_id) {
            let subs: Option<String> = r.get(13)?;
            let known: bool = r.get(18)?;
            albums.insert(
                album_id.clone(),
                AlbumInfo {
                    format: r.get(12)?,
                    subformats: serde_json::from_str(subs.as_deref().unwrap_or("[]")).unwrap_or_default(),
                    // An album not synced yet says nothing either way.
                    matched: if known { r.get(14)? } else { Some(true) },
                    studio: r.get(15)?,
                    mb_found: r.get(16)?,
                    version: r.get(17)?,
                },
            );
        }
        let al = &albums[&album_id];
        let version = file_version.or_else(|| al.version.clone());
        let unreleased = track_unreleased(
            &id,
            &album_id,
            al.format.as_deref(),
            &al.subformats,
            al.matched,
            al.studio.as_deref(),
            version.as_deref(),
            al.mb_found,
        );
        let album_fold = folded_albums.entry(album_title.clone()).or_insert_with(|| fold::fold_album(&album_title)).clone();
        let t = fold::fold_title(&title);
        let mut artists = vec![fold::fold_artist(own_artist.as_deref().unwrap_or(&album_artist))];
        if let Some(line) = &own_artist {
            let mut also = vec![fold::fold_artist(&album_artist)];
            // Other apps name one artist of several, and not always the one
            // the album is filed under.
            if crate::db::credits::has_separator(line) {
                if !lines.contains_key(line) {
                    if known.is_none() {
                        known = Some(crate::db::popular::known_names(c)?);
                    }
                    let names = crate::db::credits::split_credits(line, |n| known.as_ref().is_some_and(|k| k.contains(n)));
                    lines.insert(line.clone(), names.into_iter().map(fold::fold_artist).collect());
                }
                also.extend(lines[line].iter().cloned());
            }
            for a in also {
                if !artists.contains(&a) {
                    artists.push(a);
                }
            }
        }
        // Names that say nothing ("Various Artists") are left out, unless
        // there's no other: the ids can still match.
        if artists.len() > 1 {
            artists.retain(|a| !a.is_empty());
        }
        for a in artists {
            n += ins.execute(params![
                id,
                a,
                t.title,
                t.version,
                album_fold,
                artist_id,
                duration,
                isrc.as_deref().and_then(crate::tags::clean_isrc),
                rec.as_deref().and_then(crate::tags::clean_mbid),
                plex_mbid.as_deref().map(|m| m.trim().to_ascii_lowercase()).filter(|m| !m.is_empty()),
                unreleased as i64,
                sound.as_deref().and_then(crate::tags::clean_mbid),
            ])?;
        }
    }
    Ok(n)
}

/// Rebuilds the whole index from the synced songs (after a library sync).
/// Returns the rows written.
pub fn rebuild(c: &Connection) -> AppResult<usize> {
    c.execute("DELETE FROM song_index", [])?;
    insert(c, "", &[])
}

/// Rebuilds the rows of these album artists' songs (file tags changed).
pub fn refresh_artists(c: &Connection, artist_ids: &[String]) -> AppResult<usize> {
    let mut n = 0;
    for id in artist_ids {
        c.execute("DELETE FROM song_index WHERE artist_id = ?1", [id])?;
        n += insert(c, "WHERE t.artist_id = ?1", &[id])?;
    }
    Ok(n)
}

/// [`refresh_artists`] for the artists of these songs.
pub fn refresh_for_tracks(c: &Connection, track_ids: &[String]) -> AppResult<usize> {
    let mut st = c.prepare_cached("SELECT artist_id FROM tracks WHERE id = ?1")?;
    let mut artists: Vec<String> = Vec::new();
    for id in track_ids {
        let mut rows = st.query([id])?;
        if let Some(r) = rows.next()? {
            let a: String = r.get(0)?;
            if !artists.contains(&a) {
                artists.push(a);
            }
        }
    }
    refresh_artists(c, &artists)
}

/// A song in the library that matches a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub track_id: String,
    pub matched: Match,
    /// On an album with the same (folded) title.
    pub same_album: bool,
    /// Its VERSION tag says it's a leak or a working copy ([`says_leak`]),
    /// so it isn't the copy that was released.
    pub leak: bool,
}

/// What orders candidates that match equally well, best first.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Tie {
    other_album: bool,
    /// A side copy ([`COLS`]).
    side: bool,
    /// Not on the very album asked for ("X" when "X (Deluxe)" is there too).
    other_edition: bool,
    rank: Rank,
    quality: std::cmp::Reverse<(u8, u32, u32, u32)>,
    /// Two editions as good: the plainer title.
    title_len: usize,
}

/// Whether a VERSION note says outright that the file got out some other way
/// than the release: "OG file", "leaked export", "tracker copy". Words a
/// released version can carry too ("Demo", "Reference mix", "V2") don't say.
/// One that starts "Official" never is.
pub fn says_leak(note: &str) -> bool {
    let f = fold::fold_text(note);
    let mut words = f.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).peekable();
    if words.peek().is_some_and(|w| w.starts_with("official")) {
        return false;
    }
    words.any(|w| matches!(w, "og" | "leak" | "leaks" | "leaked" | "tracker" | "snippet" | "twitter" | "instagram"))
}

struct Row {
    track_id: String,
    key: SongKey,
    side: bool,
    leak: bool,
    album: String,
    quality: (u8, u32, u32, u32),
}

/// A side copy is a released song on an album that isn't a release, or one
/// whose VERSION tag says it's something other than the official release.
const COLS: &str = "SELECT s.track_id, s.artist_fold, s.title_fold, s.version_fold, s.album_fold, s.duration_ms,
            s.isrc, s.recording_mbid, s.plex_mbid, s.unreleased, t.codec, t.bit_depth, t.sample_rate, t.bitrate, s.sound_mbid,
            (coalesce(ast.status, '') IN ('taggedUnreleased', 'confirmedUnreleased', 'probablyUnreleased')
             OR (trim(coalesce(f.version_note, '')) <> '' AND lower(trim(f.version_note)) NOT LIKE 'official%')),
            f.version_note, t.album_title
     FROM song_index s JOIN tracks t ON t.id = s.track_id
     LEFT JOIN album_status ast ON ast.album_id = t.album_id
     LEFT JOIN file_tags f ON f.part_key = t.part_key AND f.status = 'ok'";

fn read_rows(c: &Connection, filter: &str, args: &[&dyn ToSql], out: &mut Vec<Row>) -> AppResult<()> {
    let mut st = c.prepare_cached(&format!("{COLS} WHERE {filter}"))?;
    let rows = st.query_map(params_from_iter(args.iter()), |r| {
        Ok(Row {
            track_id: r.get(0)?,
            key: SongKey {
                artist_fold: r.get(1)?,
                title_fold: r.get(2)?,
                version_fold: r.get(3)?,
                album_fold: r.get(4)?,
                duration_ms: r.get::<_, i64>(5)?.max(0) as u64,
                isrc: r.get(6)?,
                recording_mbid: r.get(7)?,
                plex_track_mbid: r.get(8)?,
                unreleased: r.get::<_, i64>(9)? != 0,
                album_artist_fold: None,
                sound_mbid: r.get(14)?,
            },
            side: r.get(15)?,
            leak: r.get::<_, Option<String>>(16)?.is_some_and(|n| says_leak(&n)),
            album: r.get(17)?,
            quality: quality(r.get::<_, Option<String>>(10)?.as_deref(), r.get(11)?, r.get(12)?, r.get(13)?),
        })
    })?;
    for r in rows {
        out.push(r?);
    }
    Ok(())
}

/// Every song in the index that matches `key`, best first: the strongest
/// tier, then confidence, then a song on an album of the same title, then
/// the official copy over a side copy, then the order songs play in (`db::merge::best_copies`: the server reached the
/// best way, then the better file). `ranks` maps server tags to how they're
/// reached now. An unreleased key matches nothing.
pub fn lookup(c: &Connection, key: &SongKey, ctx: Context, ranks: &HashMap<String, Rank>) -> AppResult<Vec<Candidate>> {
    lookup_from(c, key, ctx, ranks, None)
}

/// [`lookup`] for a song that came from `album`, as written: of an album's
/// editions, the one it names goes first.
pub fn lookup_from(c: &Connection, key: &SongKey, ctx: Context, ranks: &HashMap<String, Rank>, album: Option<&str>) -> AppResult<Vec<Candidate>> {
    let named = album.map(plain_title);
    if key.unreleased {
        return Ok(Vec::new());
    }
    let mut rows = Vec::new();
    if let Some(v) = &key.isrc {
        read_rows(c, "s.isrc = ?1", &[v], &mut rows)?;
    }
    if let Some(v) = &key.recording_mbid {
        read_rows(c, "s.recording_mbid = ?1", &[v], &mut rows)?;
    }
    if let Some(v) = &key.plex_track_mbid {
        read_rows(c, "s.plex_mbid = ?1", &[v], &mut rows)?;
    }
    if let Some(v) = &key.recording_mbid {
        read_rows(c, "s.sound_mbid = ?1", &[v], &mut rows)?;
    }
    if let Some(v) = &key.sound_mbid {
        read_rows(c, "s.recording_mbid = ?1 OR s.sound_mbid = ?1", &[v], &mut rows)?;
    }
    if !key.title_fold.is_empty() {
        for a in key.artists() {
            read_rows(c, "s.artist_fold = ?1 AND s.title_fold = ?2", &[&a, &key.title_fold], &mut rows)?;
        }
    }
    let rank = |id: &str| crate::sid::owner(id).and_then(|t| ranks.get(&t).copied()).unwrap_or(Rank::Unknown);
    let mut best: HashMap<String, (Candidate, Tie)> = HashMap::new();
    for row in rows {
        let Some(m) = compare(key, &row.key, ctx) else { continue };
        let same_album = !key.album_fold.is_empty() && key.album_fold == row.key.album_fold;
        let cand = Candidate { track_id: row.track_id.clone(), matched: m, same_album, leak: row.leak };
        let better = match best.get(&row.track_id) {
            None => true,
            Some((old, ..)) => (m.tier, std::cmp::Reverse(m.confidence)) < (old.matched.tier, std::cmp::Reverse(old.matched.confidence)),
        };
        if better {
            let tie = Tie {
                other_album: !same_album,
                side: row.side,
                other_edition: named.as_ref().is_some_and(|n| *n != plain_title(&row.album)),
                rank: rank(&row.track_id),
                quality: std::cmp::Reverse(row.quality),
                title_len: row.album.chars().count(),
            };
            best.insert(row.track_id, (cand, tie));
        }
    }
    let mut out: Vec<(Candidate, Tie)> = best.into_values().collect();
    out.sort_by(|(a, x), (b, y)| {
        let k = |c: &Candidate| (c.matched.tier, std::cmp::Reverse(c.matched.confidence));
        k(a).cmp(&k(b)).then_with(|| x.cmp(y)).then_with(|| a.track_id.cmp(&b.track_id))
    });
    Ok(out.into_iter().map(|x| x.0).collect())
}

/// An album title with only case, accents and punctuation folded, so its
/// editions stay apart.
fn plain_title(title: &str) -> String {
    let f = fold::fold_text(title);
    f.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

/// The library song that is this released song, when there is one: found by
/// its artist's other names and joint credits too, and never a leak or a
/// working copy of it.
pub fn holds_official(c: &Connection, artist: &str, title: &str, album: &str) -> AppResult<Option<String>> {
    let song = crate::import::SongIn {
        artist: artist.to_string(),
        title: title.to_string(),
        album: Some(album.trim().to_string()).filter(|a| !a.is_empty()),
        ..Default::default()
    };
    Ok(crate::import::matching::Matcher::new(c, HashMap::new()).find_released(&song)?.track_id)
}

/// The best match for `key` among songs `keep` allows (another server's,
/// say), if any.
pub fn best(
    c: &Connection,
    key: &SongKey,
    ctx: Context,
    ranks: &HashMap<String, Rank>,
    keep: impl Fn(&str) -> bool,
) -> AppResult<Option<Candidate>> {
    Ok(lookup(c, key, ctx, ranks)?.into_iter().find(|x| keep(&x.track_id)))
}
