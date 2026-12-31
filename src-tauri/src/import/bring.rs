//! Bringing music over from another app: one door, three steps.
//!
//! 1. Where from: [`read`] works out what a dropped or picked file is
//!    (`sources::detect`) and imports it the usual way (`store`). The source
//!    is then remembered as brought over ([`mark_brought`]); a source read
//!    another way (a connected account) is brought over the same way.
//! 2. What you already have: [`summary`], one sentence and two numbers.
//!    [`plan`] is what goes to the server at once: liked songs found become
//!    likes, and each playlist is made with the songs found. Missing songs
//!    show greyed until their album arrives. Unsure matches wait in the
//!    review queue and block nothing.
//! 3. Get the rest: [`albums`] are the missing songs' albums (and saved
//!    albums the library lacks), most loved first. Albums saved whole or
//!    with two or more wanted songs go first; the ones wanted for a single
//!    song are a second choice of their own ([`Group`]). Artists the user
//!    keeps away from Lidarr are left out of both ([`LeftOut`]). Getting has
//!    MusicBrainz pick each one ([`Bring::pick_pending`]) and puts it on the
//!    Get albums queue, which asks Lidarr a few a day (`lidarr::waves`), away
//!    from home through a home side or the Bridge like any request. An album
//!    that can't be found stays on the list with "Lidarr couldn't find it".
//!
//! As albums arrive ([`rematch`] after the library changes), the songs that
//! were liked are liked and the playlist songs are added, each only once and
//! never again after the user takes one out (settings `bringLikeArrivals`
//! and `bringFillPlaylists`). A newer file for the same source updates the
//! same playlists. A connected account and the same service's data download
//! are one library: what the account can read counts, the download has the
//! rest ([`LIKES`]).
//!
//! Unlike the rest of import, this writes to the server without a further
//! click: bringing music over is the click.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::matching::{Matcher, Status, album_found, library_has, tier_name};
use super::store::also_of;
use super::{SongIn, files, leaving, played, sources, store};
use crate::db::DbHandle;
use crate::db::merge::Rank;
use crate::error::{AppError, AppResult};
use crate::identity::fold::{filed_under, fold_album, fold_artist, fold_artist_as_written};
use crate::lidarr::waves::QueuedGet;

/// Where step 1 says to request a file: a streaming service's privacy page
/// (account data) and Google Takeout, and where the user makes the developer
/// app that connects an account. The page opens these and no others.
pub const REQUEST_PAGES: [&str; 3] = ["https://www.spotify.com/account/privacy/", "https://takeout.google.com/", "https://developer.spotify.com/dashboard/create"];

/// What the page says for an album by an artist whose files are left alone
/// when the library has some of it.
pub const HAVE: &str = "Your library has music from this album already, so it's left alone.";
/// What the page says for an album nothing could be found for.
pub const NOT_FOUND: &str = "Lidarr couldn't find it";
/// How often the watcher looks for arrivals and albums to pick while Platter is open.
pub const LOOK_EVERY: Duration = Duration::from_secs(10 * 60);
/// Albums picked in one go at most (MusicBrainz is asked once a second).
const PICKS_PER_PASS: usize = crate::lidarr::waves::PICKS_PER_LOOK;
/// Set when a send didn't get everything to the server; the next look
/// sends again.
const UNSENT: &str = "bring.unsent";
/// The sources brought over when the user pressed Get for every album
/// (JSON list): their later reads' new albums are got by themselves
/// (setting `bringGetNew`). A source brought over later waits for its own Get.
const GOT_ALL: &str = "bring.gotAll";
/// The artists to leave out, as last read from Lidarr (JSON [`Known`]).
const LEFT_OUT: &str = "bring.leftOut";
/// Set once albums that fell off the queue can be told from ones the user
/// took off it (before, that wasn't kept).
const KNOWS_OFF: &str = "bring.knowsOff";
/// The page reads that again after this long. Asking always reads it new.
const LEFT_OUT_FOR_MS: i64 = 10 * 60 * 1000;
/// Set once the connected account's likes were read with a data download
/// there too: the download's don't count again, also when the account's
/// list comes back empty.
const ACCOUNT_LIKES: &str = "bring.accountLikes";
/// How long the page waits for it.
const LEFT_OUT_WAIT: Duration = Duration::from_secs(5);
/// Couldn't check who to leave out: nothing is asked for.
pub const NO_LEFT_OUT: &str = "Platter couldn't check which artists to leave out, so nothing was asked for. Try again in a moment.";

/// Where an imported list's liked songs go.
pub fn liked_target(source: &str) -> String {
    format!("liked:{source}")
}

/// Where an imported playlist goes, by its source and folded name.
pub fn list_target(source: &str, name_key: &str) -> String {
    format!("pl:{source}:{name_key}")
}

/// The key an album is kept under: folded artist and title.
pub fn album_key(artist: &str, album: &str) -> String {
    format!("{}\u{1f}{}", fold_artist_as_written(artist), fold_album(album))
}

// ------------------------------------------------------------------ step 1

/// Reads, matches and stores what's at `path`, whatever it is (blocking).
/// Returns the source it came in as.
pub fn read(db: &DbHandle, path: &std::path::Path, now_ms: i64) -> AppResult<String> {
    let input = files::read_input(path)?;
    if input.is_empty() {
        return Err(AppError::Invalid(sources::UNKNOWN_FILE.into()));
    }
    let (src, parsed) = sources::detect(&input)?;
    drop(input);
    if parsed.is_empty() {
        return Err(AppError::Invalid(super::commands::nothing_usable(&parsed.skipped)));
    }
    let id = src.id;
    let prepared = db.read(|c| store::prepare(c, id, parsed, db.source_ranks()))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
    // A data download or a library file holds every playlist the source has.
    let whole = matches!(id, "streaming" | "apple");
    db.write(|c| store::write(c, id, name.as_deref(), prepared, whole, now_ms))?;
    let ranks = db.source_ranks();
    db.write(|c| {
        played::keep_up(c, ranks, now_ms);
        mark_brought(c, id, now_ms)
    })?;
    Ok(id.to_string())
}

/// Remember a source as brought over: its likes and playlists go to the server.
pub fn mark_brought(c: &Connection, source: &str, now_ms: i64) -> AppResult<()> {
    c.execute(
        "INSERT INTO import_bring_sources (source, brought_at) VALUES (?1, ?2)
         ON CONFLICT (source) DO UPDATE SET brought_at = excluded.brought_at",
        params![source, now_ms],
    )?;
    hand_over(c, DOWNLOAD, ACCOUNT)
}

/// Whether the user brought a source over, also while the server keeps it.
pub fn is_brought(c: &Connection, source: &str) -> AppResult<bool> {
    Ok(c.query_row("SELECT EXISTS (SELECT 1 FROM import_bring_sources WHERE source = ?1)", [source], |r| r.get(0))?)
}

/// Whether a playlist of the account's is on the server by name already, and
/// not one this device made there.
pub fn lists_there(c: &Connection) -> AppResult<bool> {
    let mut st = c.prepare("SELECT playlist_id FROM import_bring_lists WHERE playlist_id IS NOT NULL")?;
    let made: Vec<String> = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    let made: HashSet<String> = made.iter().map(|id| crate::db::playlists::resolve_id(c, id)).collect::<AppResult<_>>()?;
    let mut st = c.prepare("SELECT id, title FROM playlists")?;
    let mut has = c.prepare("SELECT EXISTS (SELECT 1 FROM import_playlists WHERE source = ?1 AND name_key = ?2)")?;
    for p in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (id, title) = p?;
        if !made.contains(&id) && has.query_row(params![ACCOUNT, store::name_key(&title)], |r| r.get(0))? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A service's data download, and the same service through a connected account.
pub const DOWNLOAD: &str = "streaming";
const ACCOUNT: &str = super::account::SOURCE;

/// The playlists `from` made that `to` has too go on as `to`'s, with the
/// songs sent, so the same playlist is never made twice. One `to` already
/// made (or the user deleted) stays as it is. The likes sent go along once
/// `to` has likes of its own: until then `from`'s are the ones that count,
/// and what was sent for them has to stay known.
fn hand_over(c: &Connection, from: &str, to: &str) -> AppResult<()> {
    let both: i64 = c.query_row("SELECT count(*) FROM import_bring_sources WHERE source IN (?1, ?2)", params![from, to], |r| r.get(0))?;
    if both < 2 {
        return Ok(());
    }
    let mut st = c.prepare_cached("SELECT name_key FROM import_playlists WHERE source = ?1")?;
    let keys: Vec<String> = st.query_map([to], |r| r.get(0))?.collect::<Result<_, _>>()?;
    let mut moved: Vec<(String, String)> = Vec::new();
    for k in keys {
        let (a, b) = (list_target(from, &k), list_target(to, &k));
        let free: bool = c.query_row(
            "SELECT EXISTS (SELECT 1 FROM import_bring_lists WHERE target = ?1) AND NOT EXISTS (SELECT 1 FROM import_bring_lists WHERE target = ?2)",
            params![a, b],
            |r| r.get(0),
        )?;
        if free {
            c.execute("UPDATE import_bring_lists SET target = ?2 WHERE target = ?1", params![a, b])?;
            moved.push((a, b));
        }
    }
    let likes: bool = c.query_row("SELECT EXISTS (SELECT 1 FROM import_likes WHERE source = ?1)", [to], |r| r.get(0))?;
    if likes {
        moved.push((liked_target(from), liked_target(to)));
        if to == ACCOUNT {
            crate::db::store::kv_set(c, ACCOUNT_LIKES, "1")?;
        }
    }
    for (a, b) in moved {
        // What was sent stays known as sent, and whose it was.
        c.execute(
            "INSERT INTO import_bring_applied (target, track_id, ours) SELECT ?2, track_id, ours FROM import_bring_applied WHERE target = ?1
             ON CONFLICT (target, track_id) DO UPDATE SET ours = max(ours, excluded.ours)",
            params![a, b],
        )?;
        c.execute("DELETE FROM import_bring_applied WHERE target = ?1", [a])?;
    }
    Ok(())
}

/// Sources brought over that count here, oldest first.
pub fn brought(c: &Connection) -> AppResult<Vec<String>> {
    let mut st = c.prepare_cached(&format!("SELECT source FROM import_bring_sources WHERE source IN {BROUGHT} ORDER BY brought_at, source"))?;
    Ok(st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
}

/// The server keeps the connected account in step now: nothing here counts
/// for it any more. What was sent goes back to a data download that has the
/// same lists. Returns the albums on the queue here only for the account.
fn leave_to_server(c: &mut Connection) -> AppResult<Vec<BringAlbum>> {
    let tx = c.transaction()?;
    let has = |s: &str| tx.query_row("SELECT EXISTS (SELECT 1 FROM import_bring_sources WHERE source = ?1)", [s], |r| r.get::<_, bool>(0));
    if has(DOWNLOAD)? && has(ACCOUNT)? {
        // The likes are the server's from here, so the download's still
        // don't count.
        let likes = crate::db::store::kv_get(&tx, ACCOUNT_LIKES)?;
        forget(&tx, ACCOUNT)?;
        if let Some(v) = likes {
            crate::db::store::kv_set(&tx, ACCOUNT_LIKES, &v)?;
        }
    } else {
        tx.execute("DELETE FROM import_bring_sources WHERE source = ?1", [ACCOUNT])?;
    }
    let only = albums(&tx, &LeftOut::default())?.into_iter().filter(|a| a.unwanted() && matches!(a.state, AlbumState::Picking | AlbumState::Asked)).collect();
    tx.commit()?;
    Ok(only)
}

/// What the server brought over from the account, as its page says: a data
/// download here doesn't do the same again.
pub fn server_has(c: &Connection, likes: bool, lists: &[String]) -> AppResult<()> {
    use crate::db::store::kv_set;
    let keys: Vec<String> = lists.iter().map(|l| store::name_key(l)).collect();
    kv_set(c, AWAY_LISTS, &serde_json::to_string(&keys).map_err(|e| AppError::Internal(e.to_string()))?)?;
    if likes { kv_set(c, ACCOUNT_LIKES, "1") } else { Ok(()) }
}

/// A data download was brought over here, and it isn't known yet what the
/// server has of the same.
pub fn server_unknown(c: &Connection) -> AppResult<bool> {
    Ok(c.query_row(
        "SELECT EXISTS (SELECT 1 FROM import_bring_sources WHERE source = ?1) AND NOT EXISTS (SELECT 1 FROM kv WHERE key = ?2)",
        params![DOWNLOAD, AWAY_LISTS],
        |r| r.get(0),
    )?)
}

/// The server doesn't have the account any more. It counts here again once
/// it's brought over again.
pub fn server_gone(c: &Connection) -> AppResult<()> {
    c.execute("DELETE FROM kv WHERE key IN (?1, ?2)", [super::server::AWAY_KEY, AWAY_LISTS])?;
    if !c.query_row("SELECT EXISTS (SELECT 1 FROM import_bring_sources WHERE source = ?1)", [ACCOUNT], |r| r.get::<_, bool>(0))? {
        c.execute("DELETE FROM kv WHERE key = ?1", [ACCOUNT_LIKES])?;
    }
    Ok(())
}

/// Forget what bringing a source over kept (`store::forget` calls it).
pub fn forget(c: &Connection, source: &str) -> AppResult<()> {
    if source == ACCOUNT {
        hand_over(c, ACCOUNT, DOWNLOAD)?;
        c.execute("DELETE FROM kv WHERE key = ?1", [ACCOUNT_LIKES])?;
    }
    c.execute("DELETE FROM import_bring_sources WHERE source = ?1", [source])?;
    let lists = format!("pl:{source}:");
    let len = lists.len() as i64;
    c.execute("DELETE FROM import_bring_lists WHERE substr(target, 1, ?2) = ?1", params![lists, len])?;
    c.execute("DELETE FROM import_bring_applied WHERE substr(target, 1, ?2) = ?1 OR target = ?3", params![lists, len, liked_target(source)])?;
    c.execute("DELETE FROM import_bring_leaving WHERE substr(target, 1, ?2) = ?1 OR target = ?3", params![lists, len, liked_target(source)])?;
    // Albums asked for stay: Lidarr has them on its list either way.
    Ok(())
}

// ------------------------------------------------------------------ step 2

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Counts {
    pub total: u64,
    pub found: u64,
}

/// What the files brought, against the library.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Summary {
    pub sources: Vec<String>,
    pub liked: Counts,
    /// Every song the likes and playlists name, once each.
    pub songs: Counts,
    pub playlists: u64,
    /// Songs on those playlists, each once.
    pub listed: Counts,
    /// Albums saved whole.
    pub saved: Counts,
    /// Plays the listening history brought in, and the first one (unix ms).
    pub plays: u64,
    pub plays_since: Option<i64>,
    pub missing_songs: u64,
    /// Albums to get (those of missing songs, and saved albums the library lacks).
    pub missing_albums: u64,
    /// Songs waiting in the review queue.
    pub unsure: u64,
    pub sentence: String,
}

/// "1,234" for 1234.
pub fn n(v: u64) -> String {
    let s = v.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn plural(v: u64, one: &str, many: &str) -> String {
    format!("{} {}", n(v), if v == 1 { one } else { many })
}

/// "812 of 900 liked songs are already in your library. 88 songs from 31
/// albums aren't."
pub fn sentence(s: &Summary) -> String {
    let (have, total, what, one) = if s.liked.total > 0 {
        (s.liked.found, s.liked.total, "liked songs", "liked song")
    } else {
        (s.songs.found, s.songs.total, "songs", "song")
    };
    let mut out = if total == 0 {
        String::new()
    } else if total == 1 {
        if have == 1 { format!("Your one {one} is already in your library.") } else { format!("Your one {one} isn't in your library yet.") }
    } else if have == total {
        format!("All {} {what} are already in your library.", n(total))
    } else if have == 0 {
        format!("None of the {} {what} are in your library yet.", n(total))
    } else {
        format!("{} of {} {what} are already in your library.", n(have), n(total))
    };
    let tail = if s.missing_songs > 0 {
        let verb = if s.missing_songs == 1 { "isn't" } else { "aren't" };
        if s.missing_albums > 0 {
            format!("{} from {} {verb}.", plural(s.missing_songs, "song", "songs"), plural(s.missing_albums, "album", "albums"))
        } else {
            format!("{} {verb}.", plural(s.missing_songs, "song", "songs"))
        }
    } else if s.missing_albums > 0 {
        format!("{} you saved {}.", plural(s.missing_albums, "album", "albums"), if s.missing_albums == 1 { "isn't" } else { "aren't" })
    } else {
        String::new()
    };
    if total == 0 && tail.is_empty() {
        return "Those files had no liked songs or playlists.".into();
    }
    if !out.is_empty() && !tail.is_empty() {
        out.push(' ');
    }
    out.push_str(&tail);
    out
}

/// The sources brought over that count here: not the connected account
/// while the server keeps it in step ([`super::server::AWAY_KEY`]). Its rows
/// still stand in for the download's, as below.
macro_rules! brought_sql {
    () => {
        "(SELECT source FROM import_bring_sources WHERE source <> 'streaming-account' OR NOT EXISTS (SELECT 1 FROM kv WHERE key = 'bring.away'))"
    };
}
const BROUGHT: &str = brought_sql!();
/// Whether the connected account is brought over, here or by the server.
macro_rules! account_sql {
    () => {
        "(EXISTS (SELECT 1 FROM import_bring_sources WHERE source = 'streaming-account') OR EXISTS (SELECT 1 FROM kv WHERE key = 'bring.away'))"
    };
}
/// The playlists the server brought over (JSON list of folded names), so a
/// data download here leaves those to it.
const AWAY_LISTS: &str = "bring.awayLists";

/// The brought sources' likes. A data download is a picture of the account
/// from the day it was made: once the connected account's own likes are
/// read, the download's are out of date and don't count.
const LIKES: &str = concat!(
    "(SELECT x.source, x.song_id, x.position FROM import_likes x
                      WHERE x.source IN ",
    brought_sql!(),
    " AND NOT (x.source = 'streaming'
                        AND ",
    account_sql!(),
    "
                        AND (EXISTS (SELECT 1 FROM import_likes WHERE source = 'streaming-account')
                          OR EXISTS (SELECT 1 FROM kv WHERE key = 'bring.accountLikes'))))"
);
/// Their playlists: the download's count when the account doesn't have one
/// of that name (another person's playlist, or one deleted since).
const LISTS: &str = concat!(
    "(SELECT x.id, x.source, x.name, x.name_key FROM import_playlists x
                      WHERE x.source IN ",
    brought_sql!(),
    " AND NOT (x.source = 'streaming'
                        AND ",
    account_sql!(),
    "
                        AND (EXISTS (SELECT 1 FROM import_playlists y WHERE y.source = 'streaming-account' AND y.name_key = x.name_key)
                          OR EXISTS (SELECT 1 FROM json_each((SELECT value FROM kv WHERE key = 'bring.awayLists')) j WHERE j.value = x.name_key))))"
);
/// Their saved albums, as for likes.
const SAVED: &str = concat!(
    "(SELECT x.source, x.artist, x.album, x.artist_fold, x.album_fold, x.found, x.also FROM import_albums x
                      WHERE x.source IN ",
    brought_sql!(),
    " AND NOT (x.source = 'streaming'
                        AND ",
    account_sql!(),
    "
                        AND (EXISTS (SELECT 1 FROM import_albums WHERE source = 'streaming-account')
                          OR EXISTS (SELECT 1 FROM kv WHERE key = 'bring.away'))))"
);

/// The songs a brought source's likes or playlists want.
fn wanted() -> String {
    format!(
        "(EXISTS (SELECT 1 FROM {LIKES} l WHERE l.song_id = s.id)
          OR EXISTS (SELECT 1 FROM import_playlist_items i JOIN {LISTS} p ON p.id = i.playlist_id WHERE i.song_id = s.id))"
    )
}

/// The sources whose likes count (see [`LIKES`]).
pub fn liking(c: &Connection) -> AppResult<Vec<String>> {
    let live: bool =
        c.query_row(
            concat!("SELECT ", account_sql!(), " AND (EXISTS (SELECT 1 FROM import_likes WHERE source = ?1) OR EXISTS (SELECT 1 FROM kv WHERE key = ?2))"),
            params![ACCOUNT, ACCOUNT_LIKES],
            |r| r.get(0),
        )?;
    let mut all = brought(c)?;
    if live {
        all.retain(|s| s != DOWNLOAD);
    }
    Ok(all)
}

/// Step 2's numbers, for everything brought over. A song two sources have
/// counts once.
pub fn summary(c: &Connection) -> AppResult<Summary> {
    let mut s = Summary { sources: brought(c)?, ..Default::default() };
    let counts = |sql: &str| -> AppResult<Counts> {
        Ok(c.query_row(sql, [], |r| Ok(Counts { total: r.get::<_, i64>(0)? as u64, found: r.get::<_, i64>(1)? as u64 }))?)
    };
    let each = "count(DISTINCT s.song_key), count(DISTINCT CASE WHEN s.status = 'matched' THEN s.song_key END)";
    s.liked = counts(&format!("SELECT {each} FROM {LIKES} l JOIN import_songs s ON s.id = l.song_id"))?;
    s.listed = counts(&format!(
        "SELECT {each} FROM {LISTS} p JOIN import_playlist_items i ON i.playlist_id = p.id JOIN import_songs s ON s.id = i.song_id"
    ))?;
    // Found through one source is found: the best of a song's rows.
    let mut st = c.prepare_cached(&format!(
        "SELECT min(CASE s.status WHEN 'matched' THEN 0 WHEN 'unsure' THEN 1 + s.reviewed ELSE 3 END) FROM import_songs s
         WHERE s.source IN {BROUGHT} AND {} GROUP BY s.song_key",
        wanted()
    ))?;
    for r in st.query_map([], |r| r.get::<_, i64>(0))? {
        s.songs.total += 1;
        match r? {
            0 => s.songs.found += 1,
            1 => s.unsure += 1,
            2 => {}
            _ => s.missing_songs += 1,
        }
    }
    s.playlists = c.query_row(&format!("SELECT count(*) FROM {LISTS}"), [], |r| r.get::<_, i64>(0))? as u64;
    let mut st = c.prepare_cached(&format!("SELECT min(artist), min(album), max(found), max(also) FROM {SAVED} GROUP BY artist_fold, album_fold"))?;
    for r in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, bool>(2)?, r.get(3)?)))? {
        let (artist, album, found, also) = r?;
        s.saved.total += 1;
        s.saved.found += (found || album_found(c, &artist, &also_of(also), &album)?) as u64;
    }
    (s.plays, s.plays_since) =
        c.query_row("SELECT count(*), min(played_at) FROM imported_plays WHERE source = 'file'", [], |r| Ok((r.get::<_, i64>(0)? as u64, r.get(1)?)))?;
    s.missing_albums = albums(c, &LeftOut::default())?.iter().filter(|a| a.state != AlbumState::Here).count() as u64;
    s.sentence = sentence(&s);
    Ok(s)
}

/// One playlist brought over, as the page lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BroughtList {
    pub name: String,
    /// The imported list (`pl:<n>`), for its page with the greyed rows.
    pub import_id: String,
    /// The server playlist it became; None until a song of it is found.
    pub playlist_id: Option<String>,
    /// The user deleted the server playlist: it isn't filled any more.
    pub gone: bool,
    pub total: u64,
    pub found: u64,
    /// The server playlist's cover.
    pub thumb: Option<String>,
}

pub fn lists(c: &Connection) -> AppResult<Vec<BroughtList>> {
    let mut st = c.prepare_cached(&format!(
        "SELECT p.id, p.source, p.name, p.name_key, count(i.song_id), count(CASE WHEN s.status = 'matched' THEN 1 END)
         FROM {LISTS} p LEFT JOIN import_playlist_items i ON i.playlist_id = p.id LEFT JOIN import_songs s ON s.id = i.song_id
         GROUP BY p.id ORDER BY lower(p.name), p.id"
    ))?;
    type Raw = (i64, String, String, String, i64, i64);
    let raw: Vec<Raw> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::with_capacity(raw.len());
    for (id, source, name, key, total, found) in raw {
        let made: Option<(Option<String>, bool)> = c
            .query_row("SELECT playlist_id, gone FROM import_bring_lists WHERE target = ?1", [list_target(&source, &key)], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let (playlist_id, gone) = made.unwrap_or((None, false));
        let playlist_id = match playlist_id {
            Some(p) => Some(crate::db::playlists::resolve_id(c, &p)?),
            None => None,
        };
        let thumb: Option<String> = match &playlist_id {
            Some(p) => c.query_row("SELECT thumb FROM playlists WHERE id = ?1", [p], |r| r.get(0)).optional()?.flatten(),
            None => None,
        };
        out.push(BroughtList { name, import_id: format!("pl:{id}"), playlist_id, gone, total: total as u64, found: found as u64, thumb });
    }
    Ok(out)
}

/// The missing songs of a server playlist that was brought over, in the
/// imported list's order, for its greyed "not in your library" rows.
pub fn waiting_rows(c: &Connection, playlist_id: &str) -> AppResult<Vec<store::ImportedRow>> {
    let mut st = c.prepare_cached("SELECT target, playlist_id FROM import_bring_lists WHERE playlist_id IS NOT NULL AND gone = 0")?;
    let rows: Vec<(String, String)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    let want = crate::db::playlists::resolve_id(c, playlist_id)?;
    let mut target = None;
    for (t, p) in rows {
        if crate::db::playlists::resolve_id(c, &p)? == want {
            target = Some(t);
            break;
        }
    }
    let Some(target) = target else { return Ok(Vec::new()) };
    let Some((source, key)) = target.strip_prefix("pl:").and_then(|t| t.split_once(':')) else { return Ok(Vec::new()) };
    let mut st = c.prepare_cached(
        "SELECT s.id, s.artist, s.title, s.album, s.duration_ms
         FROM import_playlists p JOIN import_playlist_items i ON i.playlist_id = p.id JOIN import_songs s ON s.id = i.song_id
         WHERE p.source = ?1 AND p.name_key = ?2 AND s.status <> 'matched' ORDER BY i.position",
    )?;
    let mut seen = HashSet::new();
    let rows = st.query_map(params![source, key], |r| {
        Ok(store::ImportedRow {
            song_id: r.get(0)?,
            artist: r.get(1)?,
            title: r.get(2)?,
            album: r.get(3)?,
            duration_ms: r.get::<_, Option<i64>>(4)?.map(|d| d as u64),
            status: Status::Missing,
            track: None,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        let r = r?;
        if seen.insert(r.song_id) {
            out.push(r);
        }
    }
    Ok(out)
}

// ------------------------------------------------------------------ what goes to the server

/// One server playlist to make or fill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListPlan {
    pub target: String,
    pub name: String,
    /// None: make it.
    pub playlist_id: Option<String>,
    pub add: Vec<String>,
    /// Songs it has already, when it's one found on the server.
    pub has: Vec<String>,
}

/// What goes to the server now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// Songs to like, by target (a source's liked list).
    pub likes: Vec<(String, Vec<String>)>,
    pub lists: Vec<ListPlan>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.likes.iter().all(|(_, v)| v.is_empty()) && self.lists.iter().all(|l| l.add.is_empty() && l.has.is_empty())
    }
}

fn applied(c: &Connection, target: &str) -> AppResult<HashSet<String>> {
    let mut st = c.prepare_cached("SELECT track_id FROM import_bring_applied WHERE target = ?1")?;
    Ok(st.query_map([target], |r| r.get(0))?.collect::<Result<_, _>>()?)
}

/// Matched songs still in the library, in order, each once, leaving out
/// those already sent to `target`.
fn fresh(c: &Connection, sql: &str, args: impl rusqlite::Params, target: &str, explicit_ok: bool) -> AppResult<Vec<String>> {
    let done = applied(c, target)?;
    let mut st = c.prepare_cached(sql)?;
    let ids: Vec<String> = st.query_map(args, |r| r.get(0))?.collect::<Result<_, _>>()?;
    let ids = ids.into_iter().map(|id| rated_copy(c, &id, explicit_ok)).collect::<AppResult<Vec<_>>>()?;
    let mut seen = HashSet::new();
    Ok(ids.into_iter().filter(|id| !done.contains(id) && seen.insert(id.clone())).collect())
}

/// Whether a library song is the explicit copy (Some(true)), the clean one
/// (Some(false)) or doesn't say: its file tag first, then a version note.
fn rating(explicit_tag: Option<bool>, version_fold: &str) -> Option<bool> {
    explicit_tag.or_else(|| {
        let words: Vec<&str> = version_fold.split([' ', ';']).collect();
        if words.iter().any(|w| *w == "explicit" || *w == "dirty") {
            Some(true)
        } else if words.contains(&"clean") {
            Some(false)
        } else {
            None
        }
    })
}

/// Clean and explicit copies of a song match the same, and the file names
/// neither. When the library has both, the copy the Explicit content setting
/// plays: explicit unless it's filtered. Same album first.
pub fn rated_copy(c: &Connection, track_id: &str, explicit_ok: bool) -> AppResult<String> {
    let mut st = c.prepare_cached(
        "SELECT b.track_id, b.version_fold, b.album_fold, b.duration_ms,
                coalesce(f.explicit, (SELECT x.explicit FROM explicit_found x WHERE x.track_id = b.track_id)), b.track_id = a.track_id
         FROM song_index a JOIN song_index b ON b.artist_fold = a.artist_fold AND b.title_fold = a.title_fold AND b.unreleased = 0
         LEFT JOIN tracks t ON t.id = b.track_id LEFT JOIN file_tags f ON f.part_key = t.part_key AND f.status = 'ok'
         WHERE a.track_id = ?1",
    )?;
    type Row = (String, String, String, i64, Option<bool>, bool);
    let rows: Vec<Row> = st.query_map([track_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?.collect::<Result<_, _>>()?;
    let Some(me) = rows.iter().find(|r| r.5) else { return Ok(track_id.to_string()) };
    // A copy that doesn't say counts as either; one that says the other way doesn't play.
    let plays = |r: &Row| rating(r.4, &r.1) != Some(!explicit_ok);
    if plays(me) {
        return Ok(track_id.to_string());
    }
    let core = crate::identity::fold::version_core(&me.1);
    let close = |d: i64| me.3 == 0 || d == 0 || (me.3 - d).abs() <= 5_000;
    let mut other: Vec<&Row> = rows
        .iter()
        .filter(|r| !r.5 && close(r.3) && plays(r) && crate::identity::fold::version_core(&r.1) == core)
        .collect();
    other.sort_by_key(|r| (rating(r.4, &r.1) != Some(explicit_ok), r.2 != me.2, r.0.clone()));
    Ok(other.first().map_or_else(|| track_id.to_string(), |r| r.0.clone()))
}

/// A song found when its file was brought over, or picked by the user in
/// review, always goes; one that arrived later only when `?2` (the setting
/// for arrivals) says so.
const SENDABLE: &str = "(?2 OR s.reviewed = 1
                         OR coalesce(s.matched_at, 0) <= coalesce((SELECT b.brought_at FROM import_bring_sources b WHERE b.source = s.source), 0))";

/// What to send: the liked songs found and not liked by this before, and
/// the playlists to make and the songs to add. Songs that arrived after
/// their file was brought over are liked with `like_arrivals` and added to
/// their playlists with `fill_arrivals`.
pub fn plan(c: &Connection, like_arrivals: bool, fill_arrivals: bool, explicit_ok: bool) -> AppResult<Plan> {
    let mut out = Plan::default();
    for src in &liking(c)? {
        let target = liked_target(src);
        let ids = fresh(
            c,
            &format!(
                "SELECT s.track_id FROM import_likes l JOIN import_songs s ON s.id = l.song_id JOIN tracks t ON t.id = s.track_id
                 WHERE l.source = ?1 AND s.status = 'matched' AND {SENDABLE} ORDER BY l.position"
            ),
            params![src, like_arrivals],
            &target,
            explicit_ok,
        )?;
        if !ids.is_empty() {
            out.likes.push((target, ids));
        }
    }
    {
        let mut st = c.prepare_cached(&format!("SELECT id, source, name, name_key FROM {LISTS} ORDER BY id"))?;
        let rows: Vec<(i64, String, String, String)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<Result<_, _>>()?;
        for (id, source, name, key) in rows {
            let target = list_target(&source, &key);
            let made: Option<(Option<String>, bool)> = c
                .query_row("SELECT playlist_id, gone FROM import_bring_lists WHERE target = ?1", [&target], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let (mut playlist_id, gone) = made.unwrap_or((None, false));
            if gone {
                continue;
            }
            let mut add = fresh(
                c,
                &format!(
                    "SELECT s.track_id FROM import_playlist_items i JOIN import_songs s ON s.id = i.song_id JOIN tracks t ON t.id = s.track_id
                     WHERE i.playlist_id = ?1 AND s.status = 'matched' AND {SENDABLE} ORDER BY i.position"
                ),
                params![id, fill_arrivals],
                &target,
                explicit_ok,
            )?;
            let mut has = Vec::new();
            if playlist_id.is_none() && !add.is_empty() {
                let want: HashSet<String> = add.iter().cloned().collect();
                if let Some((id, there)) = same_list(c, &name, &want)? {
                    add.retain(|t| !there.contains(t));
                    (playlist_id, has) = (Some(id), there);
                }
            }
            if !add.is_empty() || !has.is_empty() {
                out.lists.push(ListPlan { target, name, playlist_id, add, has });
            }
        }
    }
    Ok(out)
}

/// Remember songs sent to a target, and the playlist a list became. `ours`
/// are the ones this changed (a song liked before isn't), which may be
/// taken off again when they leave the account ([`leaving`]).
pub fn record(c: &mut Connection, target: &str, list: Option<(&str, &str)>, ids: &[String], ours: &[String]) -> AppResult<()> {
    let tx = c.transaction()?;
    if let Some((name, playlist_id)) = list {
        tx.execute(
            "INSERT INTO import_bring_lists (target, name, playlist_id) VALUES (?1, ?2, ?3)
             ON CONFLICT (target) DO UPDATE SET name = excluded.name, playlist_id = excluded.playlist_id",
            params![target, name, playlist_id],
        )?;
    }
    {
        let mut ins = tx.prepare_cached("INSERT OR IGNORE INTO import_bring_applied (target, track_id, ours) VALUES (?1, ?2, ?3)")?;
        for id in ids {
            ins.execute(params![target, id, ours.contains(id)])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// A playlist name the server takes: trimmed, and cut to
/// [`TITLE_MAX`](crate::db::playlists::TITLE_MAX) characters keeping a
/// " (2)" on the end, so two long names that differ only there stay apart.
pub fn fit_title(name: &str) -> String {
    let max = crate::db::playlists::TITLE_MAX;
    let name = name.trim();
    if name.is_empty() {
        return "Playlist".into();
    }
    if name.chars().count() <= max {
        return name.to_string();
    }
    let tail = name
        .strip_suffix(')')
        .and_then(|r| r.rfind(" (").map(|i| (i, &r[i + 2..])))
        .filter(|(_, d)| !d.is_empty() && d.len() < 6 && d.chars().all(|c| c.is_ascii_digit()))
        .map(|(i, _)| i);
    let (base, tail) = match tail {
        Some(i) => (&name[..i], &name[i..]),
        None => (name, ""),
    };
    let base: String = base.chars().take(max - tail.chars().count()).collect();
    format!("{}{tail}", base.trim_end())
}

/// A playlist on the server already that's this list, made by another device
/// or by hand: the same name, not another list's, and at least half its songs
/// on this one. Filling it beats making a second one. With it, the songs of
/// `want` it has.
fn same_list(c: &Connection, name: &str, want: &HashSet<String>) -> AppResult<Option<(String, Vec<String>)>> {
    let key = store::name_key(&fit_title(name));
    let taken: HashSet<String> = {
        let mut st = c.prepare_cached("SELECT playlist_id FROM import_bring_lists WHERE playlist_id IS NOT NULL")?;
        let ids: Vec<String> = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        ids.iter().map(|p| crate::db::playlists::resolve_id(c, p)).collect::<AppResult<_>>()?
    };
    let mut st = c.prepare_cached("SELECT id, title FROM playlists WHERE smart = 0 ORDER BY pk")?;
    let all: Vec<(String, String)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    for (id, title) in all {
        if store::name_key(&title) != key || taken.contains(&crate::db::playlists::resolve_id(c, &id)?) {
            continue;
        }
        let songs: HashSet<String> = crate::db::playlists::items(c, &id)?.into_iter().map(|i| i.track_id).collect();
        let has: Vec<String> = songs.iter().filter(|s| want.contains(*s)).cloned().collect();
        if !has.is_empty() && has.len() * 2 >= songs.len() {
            return Ok(Some((id, has)));
        }
    }
    Ok(None)
}

/// Note whether a send left anything for the next look (see [`UNSENT`]).
fn note_unsent(c: &Connection, failed: bool) -> AppResult<()> {
    if failed {
        crate::db::store::kv_set(c, UNSENT, "1")
    } else {
        c.execute("DELETE FROM kv WHERE key = ?1", [UNSENT])?;
        Ok(())
    }
}

/// The user deleted the playlist a list became: leave it be from now on.
pub fn mark_gone(c: &Connection, target: &str) -> AppResult<()> {
    c.execute("UPDATE import_bring_lists SET gone = 1 WHERE target = ?1", [target])?;
    Ok(())
}

// ------------------------------------------------------------------ arrivals

/// Looks again for the brought sources' missing songs (after the library
/// changed). Returns how many are found or unsure now.
pub fn rematch(c: &mut Connection, ranks: HashMap<String, Rank>, now_ms: i64) -> AppResult<usize> {
    let rows: Vec<(i64, SongIn)> = {
        let mut st = c.prepare_cached(&format!(
            "SELECT id, artist, title, album, duration_ms, isrc, also FROM import_songs s
             WHERE source IN {BROUGHT} AND status = 'missing' AND reviewed = 0"
        ))?;
        st.query_map([], |r| {
            Ok((
                r.get(0)?,
                SongIn {
                    artist: r.get(1)?,
                    title: r.get(2)?,
                    album: r.get(3)?,
                    duration_ms: r.get::<_, Option<i64>>(4)?.map(|d| d.max(0) as u64),
                    isrc: r.get(5)?,
                    service_id: None,
                    also: also_of(r.get(6)?),
                },
            ))
        })?
        .collect::<Result<_, _>>()?
    };
    if rows.is_empty() {
        return Ok(0);
    }
    let mut found = Vec::new();
    {
        let mut m = Matcher::new(c, ranks);
        for (id, s) in &rows {
            let o = m.find_released(s)?;
            if o.status != Status::Missing {
                found.push((*id, o));
            }
        }
    }
    if found.is_empty() {
        return Ok(0);
    }
    let tx = c.transaction()?;
    {
        let mut up = tx.prepare_cached(
            // Found after its file was brought over, so later than that
            // even within the same moment (sending tells the two apart).
            "UPDATE import_songs SET status = ?2, track_id = ?3, tier = ?4, confidence = ?5, candidates = ?6,
                 matched_at = max(?7, coalesce((SELECT b.brought_at + 1 FROM import_bring_sources b WHERE b.source = import_songs.source), ?7))
             WHERE id = ?1",
        )?;
        for (id, o) in &found {
            up.execute(params![
                id,
                o.status.as_str(),
                o.track_id,
                o.tier.map(tier_name),
                o.confidence as i64,
                serde_json::to_string(&o.candidates).unwrap_or_else(|_| "[]".into()),
                o.track_id.as_ref().map(|_| now_ms),
            ])?;
        }
    }
    tx.commit()?;
    Ok(found.len())
}

// ------------------------------------------------------------------ step 3

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AlbumState {
    /// Not asked for yet.
    Missing,
    /// MusicBrainz is picking which release it is.
    Picking,
    /// On the Get albums queue, or asked of Lidarr.
    Asked,
    /// Nothing could be found for it.
    NotFound,
    /// In the library now.
    Here,
}

impl AlbumState {
    fn as_str(self) -> &'static str {
        match self {
            AlbumState::Missing => "missing",
            AlbumState::Picking => "picking",
            AlbumState::Asked => "asked",
            AlbumState::NotFound => "notFound",
            AlbumState::Here => "here",
        }
    }

    fn parse(s: &str) -> AlbumState {
        match s {
            "picking" | PICKING_BY_HAND => AlbumState::Picking,
            "asked" | ASKED_BY_HAND => AlbumState::Asked,
            "notFound" => AlbumState::NotFound,
            "here" => AlbumState::Here,
            _ => AlbumState::Missing,
        }
    }
}

/// Which Get an album goes with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Group {
    /// Saved whole, or wanted for two or more songs: these go first.
    #[default]
    Main,
    /// Wanted for one song.
    Single,
    /// By an artist whose music Platter keeps away from Lidarr.
    Protected,
    /// By an artist the user blocked in Lidarr.
    Blocked,
}

/// Why an artist is left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Why {
    Protected,
    Blocked,
    /// By an artist whose own files Platter leaves alone, and the library
    /// has the album ([`LeftOut::kept`]).
    Have,
}

impl Why {
    fn group(self) -> Group {
        match self {
            Why::Protected | Why::Have => Group::Protected,
            Why::Blocked => Group::Blocked,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Why::Protected => "protected",
            Why::Blocked => "blocked",
            Why::Have => "have",
        }
    }
}

/// The artists getting the rest leaves out: the user's Protected ones and
/// those on Lidarr's import list exclusions. A name is enough here: leaving
/// out someone else of the same name costs a click, asking for the wrong
/// artist can't be taken back. Whoever goes by another name in the lists is
/// caught by id once MusicBrainz has picked the album.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LeftOut {
    /// By folded name.
    pub names: BTreeMap<String, Why>,
    /// By MusicBrainz artist id.
    pub mbids: BTreeMap<String, Why>,
    /// Release groups the library has by the Protected artists.
    pub groups: BTreeSet<String>,
    /// Every Protected artist's folded name, by folded name and by id, those
    /// Lidarr keeps in a folder of their own too (`ArtistMode::beside`). What
    /// the library has nothing of by the latter may come in there; an album
    /// it has any of never does, by hand either.
    pub kept: BTreeMap<String, String>,
}

/// The artists on Lidarr's import list exclusions, without those `beside`:
/// their exclusion keeps Lidarr's own lists off them, and Lidarr has them.
pub async fn blocked(lidarr: &crate::lidarr::Lidarr) -> AppResult<Vec<crate::lidarr::api::Exclusion>> {
    let mut all = lidarr.excluded().await?;
    if !all.is_empty() {
        match lidarr.modes_now().await {
            Ok(modes) => all.retain(|e| {
                !modes.iter().any(|m| m.beside && m.mbid.as_deref().is_some_and(|x| x.trim().eq_ignore_ascii_case(e.foreign_id.trim())))
            }),
            // Not known who has a folder of their own: everyone on the list
            // stays left out.
            Err(e) => tracing::info!("artist folders not read: {}", e.message()),
        }
    }
    Ok(all)
}

impl LeftOut {
    pub fn add(&mut self, name: &str, mbid: Option<&str>, why: Why) {
        let put = |m: &mut BTreeMap<String, Why>, k: String| {
            // Blocked says more than Protected.
            if !k.is_empty() && m.get(&k) != Some(&Why::Blocked) {
                m.insert(k, why);
            }
        };
        put(&mut self.names, fold_artist(name));
        put(&mut self.mbids, mbid.unwrap_or_default().trim().to_ascii_lowercase());
    }

    pub(super) fn add_kept(&mut self, modes: &[crate::lidarr::modes::ArtistMode]) {
        for m in modes.iter().filter(|m| m.protected()) {
            let name = fold_artist(&m.name);
            self.kept.insert(name.clone(), name.clone());
            self.kept.extend(m.mbid.as_deref().map(|x| (x.trim().to_ascii_lowercase(), name)));
            self.groups.extend(m.release_groups.iter().map(|g| g.trim().to_ascii_lowercase()));
        }
        self.kept.remove("");
    }

    /// Those of these artists (names, and MusicBrainz ids) whose own files
    /// are left alone ([`LeftOut::kept`]), by folded name.
    fn kept_among<'a>(&self, names: impl IntoIterator<Item = &'a str>, ids: &[String]) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        if self.kept.is_empty() {
            return out;
        }
        for n in names {
            let a = fold_artist(n);
            out.extend(self.kept.get(&a).or_else(|| self.kept.get(filed_under(&a)?)).map(String::as_str));
        }
        out.extend(ids.iter().filter_map(|i| self.kept.get(&i.trim().to_ascii_lowercase())).map(String::as_str));
        out
    }

    /// Whether an album is by an artist whose own files are left alone, alone
    /// or with others, and the library has something of it under any of
    /// `titles`: then it's never asked for.
    fn has_already(&self, c: &Connection, artist: &str, also: &[String], ids: &[String], titles: &[&str]) -> AppResult<bool> {
        let names = || std::iter::once(artist).chain(also.iter().map(String::as_str));
        let kept = self.kept_among(names(), ids);
        if kept.is_empty() {
            return Ok(false);
        }
        for t in titles {
            if library_has(c, names().chain(kept.iter().copied()), t)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Read from Lidarr now.
    pub async fn read(lidarr: &crate::lidarr::Lidarr) -> AppResult<LeftOut> {
        let mut out = LeftOut::default();
        let modes = lidarr.modes_now().await?;
        out.add_kept(&modes);
        for m in modes {
            let why = if m.beside {
                continue;
            } else if m.excluded {
                Why::Blocked
            } else if m.protected() {
                Why::Protected
            } else {
                continue;
            };
            out.add(&m.name, m.mbid.as_deref(), why);
        }
        for e in blocked(lidarr).await? {
            out.add(&e.artist_name, Some(&e.foreign_id), Why::Blocked);
        }
        Ok(out)
    }

    /// Those an album the user asked for by name is left out for: a
    /// protected artist's is theirs to ask for, a blocked one's never.
    pub fn by_hand(&self) -> LeftOut {
        let blocked = |m: &BTreeMap<String, Why>| m.iter().filter(|(_, w)| **w == Why::Blocked).map(|(k, w)| (k.clone(), *w)).collect();
        LeftOut { names: blocked(&self.names), mbids: blocked(&self.mbids), groups: self.groups.clone(), kept: self.kept.clone() }
    }

    /// Whether an album waiting on the queue is to be left out. One queued
    /// from an artist's page isn't this list's business.
    pub fn queued(&self, q: &QueuedGet) -> Option<Why> {
        if q.artist_mbid.is_some() || q.artist_id.is_some() {
            return None;
        }
        let find = |l: &LeftOut| l.by_name(&q.artist).or_else(|| l.by_id(&q.release_group_id, q.credits.iter().map(String::as_str)));
        if q.by_hand { find(&self.by_hand()) } else { find(self) }
    }

    /// Whether the library has something of an album on the queue by now, by
    /// an artist whose own files are left alone ([`LeftOut::queued`] doesn't
    /// look there).
    pub fn queued_have(&self, c: &Connection, q: &QueuedGet) -> AppResult<bool> {
        if q.artist_mbid.is_some() || q.artist_id.is_some() {
            return Ok(false);
        }
        self.has_already(c, &q.artist, &[], &q.credits, &[&q.title])
    }

    pub fn by_name(&self, artist: &str) -> Option<Why> {
        let a = fold_artist(artist);
        self.names.get(&a).or_else(|| self.names.get(filed_under(&a)?)).copied()
    }

    pub fn by_id<'a>(&self, release_group: &str, artists: impl IntoIterator<Item = &'a str>) -> Option<Why> {
        let ids: Vec<String> = artists.into_iter().map(|m| m.trim().to_ascii_lowercase()).collect();
        let rg = release_group.trim().to_ascii_lowercase();
        // An album can be on the exclusion list by itself.
        if let Some(why) = ids.iter().chain([&rg]).find_map(|m| self.mbids.get(m).copied()) {
            return Some(why);
        }
        self.groups.contains(&rg).then_some(Why::Have)
    }
}

/// [`LeftOut`] and when it was read (unix ms).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Known {
    at: i64,
    left: LeftOut,
}

fn known(c: &Connection) -> AppResult<Option<Known>> {
    Ok(crate::db::store::kv_get(c, LEFT_OUT)?.and_then(|s| serde_json::from_str(&s).ok()))
}

/// An album to get.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BringAlbum {
    pub key: String,
    pub artist: String,
    pub album: String,
    /// Its songs the likes and playlists want.
    pub songs: u64,
    /// How many of those are liked.
    pub liked: u64,
    /// Saved whole.
    pub saved: bool,
    pub group: Group,
    pub state: AlbumState,
    pub reason: Option<String>,
    pub release_group_id: Option<String>,
    /// Its cover, once MusicBrainz has picked it.
    pub thumb: Option<String>,
    /// Wanted for one song when Get was pressed for the others: waits for
    /// the button for those.
    #[serde(skip)]
    held: bool,
    /// The user took it off the queue: only their Get asks again.
    #[serde(skip)]
    taken_off: bool,
    /// Asked for by name, not with the rest.
    #[serde(skip)]
    by_hand: bool,
    /// The other artists it or its songs are credited to.
    #[serde(skip)]
    also: Vec<String>,
}

impl BringAlbum {
    fn new(key: String, artist: String, album: String) -> Self {
        BringAlbum {
            key,
            artist,
            album,
            songs: 0,
            liked: 0,
            saved: false,
            group: Group::Main,
            state: AlbumState::Missing,
            reason: None,
            release_group_id: None,
            thumb: None,
            held: false,
            taken_off: false,
            by_hand: false,
            also: Vec::new(),
        }
    }

    fn credit(&mut self, also: Option<String>) {
        for a in also_of(also) {
            if !self.also.contains(&a) {
                self.also.push(a);
            }
        }
    }

    /// By an artist whose files are left alone, and the library has some of
    /// it: never asked for, not by name either.
    fn have(&self) -> bool {
        self.group == Group::Protected && self.reason.as_deref() == Some(HAVE)
    }

    /// Wanted for one song only.
    fn single(&self) -> bool {
        !self.saved && self.songs < 2
    }

    /// Nothing brought over wants it any more.
    fn unwanted(&self) -> bool {
        !self.saved && self.songs == 0
    }
}

/// What a row of `import_bring_albums` says besides an [`AlbumState`]: not
/// asked for and waiting for the one-song Get, taken off the queue by the
/// user, asked for by name, or found by MusicBrainz to be by an artist left
/// out (a [`Why`]).
const HELD: &str = "held";
const TAKEN_OFF: &str = "takenOff";
const PICKING_BY_HAND: &str = "pickingByHand";
const ASKED_BY_HAND: &str = "askedByHand";

/// Every album to get, most loved first (liked songs, then songs wanted),
/// with how asking for it went. Albums that arrived stay, as Here.
pub fn albums(c: &Connection, left: &LeftOut) -> AppResult<Vec<BringAlbum>> {
    let mut by_key: HashMap<String, BringAlbum> = HashMap::new();
    let mut st = c.prepare_cached(&format!(
        "SELECT s.artist, s.album, max(EXISTS (SELECT 1 FROM {LIKES} l WHERE l.song_id = s.id)), max(s.also) FROM import_songs s
         WHERE s.source IN {BROUGHT} AND s.status = 'missing' AND trim(coalesce(s.album, '')) <> '' AND {}
         GROUP BY s.song_key",
        wanted()
    ))?;
    // By song, so one two sources want counts once.
    type Song = (String, String, bool, Option<String>);
    let rows: Vec<Song> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<Result<_, _>>()?;
    for (artist, album, liked, also) in rows {
        let key = album_key(&artist, &album);
        if key.ends_with('\u{1f}') {
            continue;
        }
        let a = by_key.entry(key.clone()).or_insert_with(|| BringAlbum::new(key, artist, album));
        a.songs += 1;
        a.liked += liked as u64;
        a.credit(also);
    }
    // Saved albums the library lacks.
    let mut st = c.prepare_cached(&format!("SELECT artist, album, also FROM {SAVED} WHERE found = 0"))?;
    let saved: Vec<(String, String, Option<String>)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<_, _>>()?;
    for (artist, album, also) in saved {
        let key = album_key(&artist, &album);
        if key.ends_with('\u{1f}') || album_found(c, &artist, &also_of(also.clone()), &album)? {
            continue;
        }
        let a = by_key.entry(key.clone()).or_insert_with(|| BringAlbum::new(key, artist, album));
        a.saved = true;
        a.credit(also);
    }
    for a in by_key.values_mut() {
        a.group = match left.by_name(&a.artist) {
            Some(Why::Blocked) => Group::Blocked,
            _ if left.has_already(c, &a.artist, &a.also, &[], &[&a.album])? => {
                a.reason = Some(HAVE.into());
                Group::Protected
            }
            Some(why) => why.group(),
            None if a.single() => Group::Single,
            None => Group::Main,
        };
    }
    // How asking went, and albums that arrived.
    let mut st = c.prepare_cached("SELECT key, artist, album, state, release_group_id, reason FROM import_bring_albums")?;
    type Raw = (String, String, String, String, Option<String>, Option<String>);
    let asked: Vec<Raw> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?.collect::<Result<_, _>>()?;
    for (key, artist, album, state, rg, reason) in asked {
        if matches!(state.as_str(), HELD | TAKEN_OFF | "protected" | "blocked" | "have") {
            // Not asked for: on the list only while something wants it.
            if let Some(a) = by_key.get_mut(&key) {
                match state.as_str() {
                    HELD => a.held = true,
                    TAKEN_OFF => a.taken_off = true,
                    "have" => {
                        a.group = Group::Protected;
                        a.reason = Some(HAVE.into());
                    }
                    "protected" => a.group = Group::Protected,
                    _ => a.group = Group::Blocked,
                }
            }
            continue;
        }
        let a = by_key.entry(key.clone()).or_insert_with(|| BringAlbum::new(key, artist.clone(), album.clone()));
        let here = album_found(c, &artist, &a.also, &album)?;
        a.state = if here { AlbumState::Here } else { AlbumState::parse(&state) };
        a.by_hand = matches!(state.as_str(), PICKING_BY_HAND | ASKED_BY_HAND);
        a.thumb = rg.as_deref().and_then(crate::lidarr::request::cover_thumb);
        a.release_group_id = rg;
        a.reason = if a.state == AlbumState::NotFound { reason } else { None };
    }
    let mut out: Vec<BringAlbum> = by_key.into_values().collect();
    out.sort_by(|a, b| {
        b.liked
            .cmp(&a.liked)
            .then(b.songs.cmp(&a.songs))
            .then_with(|| a.artist.to_lowercase().cmp(&b.artist.to_lowercase()))
            .then_with(|| a.album.to_lowercase().cmp(&b.album.to_lowercase()))
    });
    Ok(out)
}

/// "31 albums on the way, 4 here so far".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    /// Not asked for yet, of the ones that go first ([`Group::Main`]).
    pub to_get: u64,
    /// Not asked for yet, wanted for one song.
    pub singles: u64,
    /// Not asked for because their artist is left out.
    pub left_out: u64,
    /// Asked for (those here included).
    pub on_the_way: u64,
    pub here: u64,
    pub not_found: u64,
}

pub fn progress(list: &[BringAlbum]) -> Progress {
    let mut p = Progress::default();
    for a in list {
        match a.state {
            AlbumState::Missing => match a.group {
                Group::Main => p.to_get += 1,
                Group::Single => p.singles += 1,
                Group::Protected | Group::Blocked => p.left_out += 1,
            },
            AlbumState::Picking | AlbumState::Asked => p.on_the_way += 1,
            AlbumState::Here => {
                p.on_the_way += 1;
                p.here += 1;
            }
            AlbumState::NotFound => p.not_found += 1,
        }
    }
    p
}

/// The sources Get was pressed for all of (see [`GOT_ALL`]).
fn got_all(c: &Connection) -> AppResult<Vec<String>> {
    Ok(crate::db::store::kv_get(c, GOT_ALL)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default())
}

/// Whether Get was pressed for everything a source brought.
pub fn gets_new(c: &Connection, source: &str) -> AppResult<bool> {
    Ok(got_all(c)?.iter().any(|s| s == source))
}

/// From here on these sources' new albums are got by themselves.
pub fn note_got_all(c: &Connection, sources: &[String]) -> AppResult<()> {
    let mut got = got_all(c)?;
    got.extend_from_slice(sources);
    got.sort();
    got.dedup();
    let json = serde_json::to_string(&got).map_err(|e| AppError::Internal(e.to_string()))?;
    crate::db::store::kv_set(c, GOT_ALL, &json)
}

/// The albums the user asked for, left for later or took off the queue
/// (key, artist, album, state), for another device to go on with. What
/// Lidarr or MusicBrainz said is looked up again there.
pub fn album_choices(c: &Connection) -> AppResult<Vec<(String, String, String, String)>> {
    let mut st = c.prepare("SELECT key, artist, album, state FROM import_bring_albums WHERE state NOT IN ('protected', 'blocked', 'have') ORDER BY asked_at, rowid")?;
    Ok(st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<Result<_, _>>()?)
}

/// Joins [`album_choices`] from another device to what's here. An album
/// here already keeps its own row.
pub fn take_album_choices(c: &Connection, albums: &[(String, String, String, String)], now_ms: i64) -> AppResult<()> {
    let mut ins = c.prepare("INSERT OR IGNORE INTO import_bring_albums (key, artist, album, asked_at, state) VALUES (?1, ?2, ?3, ?4, ?5)")?;
    for (i, (key, artist, album, state)) in albums.iter().enumerate() {
        let state = match state.as_str() {
            HELD => HELD,
            TAKEN_OFF => TAKEN_OFF,
            PICKING_BY_HAND | ASKED_BY_HAND => PICKING_BY_HAND,
            "picking" | "asked" => "picking",
            // Not found: looked for again when the user asks.
            _ => continue,
        };
        ins.execute(params![key, artist, album, now_ms + i as i64, state])?;
    }
    Ok(())
}

/// The album keys these sources' missing songs and saved albums want.
fn album_keys_of(c: &Connection, sources: &[String]) -> AppResult<HashSet<String>> {
    let mut out = HashSet::new();
    let mut songs = c.prepare_cached(&format!(
        "SELECT s.artist, s.album FROM import_songs s
         WHERE s.source = ?1 AND s.status = 'missing' AND trim(coalesce(s.album, '')) <> '' AND {}",
        wanted()
    ))?;
    let mut saved = c.prepare_cached(&format!("SELECT artist, album FROM {SAVED} WHERE source = ?1 AND found = 0"))?;
    for src in sources {
        for r in songs.query_map([src], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (artist, album) = r?;
            out.insert(album_key(&artist, &album));
        }
        for r in saved.query_map([src], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (artist, album) = r?;
            out.insert(album_key(&artist, &album));
        }
    }
    Ok(out)
}

/// Which albums to get.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Ask {
    /// The ones that go first. The one-song albums there are now wait for
    /// [`Ask::Singles`].
    Main,
    /// The ones wanted for one song.
    Singles,
    /// These, by key: a not-found one again, or one by a Protected artist.
    /// Never one by a blocked artist, or one the library has ([`HAVE`]).
    These(Vec<String>),
}

/// Put albums on the list to pick, most loved first. Returns how many.
pub fn mark_wanted(c: &mut Connection, ask: &Ask, left: &LeftOut, now_ms: i64) -> AppResult<usize> {
    let list = albums(c, left)?;
    let tx = c.transaction()?;
    let mut n = 0;
    {
        let mut ins = tx.prepare_cached(
            "INSERT INTO import_bring_albums (key, artist, album, asked_at, state, release_group_id, reason) VALUES (?1, ?2, ?3, ?4, ?5, NULL, NULL)
             ON CONFLICT (key) DO UPDATE SET asked_at = excluded.asked_at, state = excluded.state, release_group_id = NULL, reason = NULL",
        )?;
        for a in &list {
            let missing = a.state == AlbumState::Missing;
            let state = match ask {
                Ask::These(k) if k.contains(&a.key) && a.state != AlbumState::Here && a.group != Group::Blocked && !a.have() => PICKING_BY_HAND,
                Ask::Main if missing && a.group == Group::Main => "picking",
                Ask::Singles if missing && a.group == Group::Single => "picking",
                // Not one MusicBrainz said is by someone left out: that's kept.
                Ask::Main if missing && a.single() && (a.group == Group::Single || left.by_name(&a.artist).is_some()) => HELD,
                _ => continue,
            };
            // Later ones a little later, so they're picked in this order.
            ins.execute(params![a.key, a.artist, a.album, now_ms + n as i64, state])?;
            n += (state != HELD) as usize;
        }
    }
    tx.commit()?;
    Ok(n)
}

/// An album waiting for MusicBrainz.
pub struct ToPick {
    pub key: String,
    pub artist: String,
    pub album: String,
    /// Asked for by name: gets it unless they're blocked.
    pub by_hand: bool,
}

/// Albums waiting for MusicBrainz, in the order asked.
pub fn picking(c: &Connection) -> AppResult<Vec<ToPick>> {
    let mut st = c.prepare_cached("SELECT key, artist, album, state = ?1 FROM import_bring_albums WHERE state IN ('picking', ?1) ORDER BY asked_at, rowid")?;
    Ok(st
        .query_map([PICKING_BY_HAND], |r| Ok(ToPick { key: r.get(0)?, artist: r.get(1)?, album: r.get(2)?, by_hand: r.get(3)? }))?
        .collect::<Result<_, _>>()?)
}

pub fn set_album(c: &Connection, key: &str, state: AlbumState, release_group_id: Option<&str>, reason: Option<&str>) -> AppResult<()> {
    c.execute(
        "UPDATE import_bring_albums SET state = CASE WHEN ?2 = 'asked' AND state = ?5 THEN ?6 ELSE ?2 END,
             release_group_id = coalesce(?3, release_group_id), reason = ?4 WHERE key = ?1",
        params![key, state.as_str(), release_group_id, reason, PICKING_BY_HAND, ASKED_BY_HAND],
    )?;
    Ok(())
}

/// An album asked for before goes back to be picked, keeping its turn.
fn pick_again(c: &Connection, key: &str) -> AppResult<()> {
    c.execute(
        "UPDATE import_bring_albums SET state = CASE state WHEN ?2 THEN ?3 ELSE 'picking' END, release_group_id = NULL, reason = NULL WHERE key = ?1",
        params![key, ASKED_BY_HAND, PICKING_BY_HAND],
    )?;
    Ok(())
}

/// It's by an artist left out: back to not asked for.
fn leave_out(c: &Connection, key: &str, why: Why) -> AppResult<()> {
    c.execute("UPDATE import_bring_albums SET state = ?2, release_group_id = NULL, reason = NULL WHERE key = ?1", params![key, why.as_str()])?;
    Ok(())
}

// ------------------------------------------------------------------ the service

/// Where likes and playlists go: the app's like and playlist queues, which
/// reach the server when it's online.
#[async_trait]
pub trait Server: Send + Sync {
    /// Like songs; returns the ones that weren't liked before.
    async fn like(&self, track_ids: Vec<String>) -> AppResult<Vec<String>>;
    async fn unlike(&self, track_ids: Vec<String>) -> AppResult<()>;
    /// Make a playlist; returns its id.
    async fn create(&self, name: &str, track_ids: Vec<String>) -> AppResult<String>;
    /// Add at the end. NotFound when the playlist is gone.
    async fn add(&self, playlist_id: &str, track_ids: Vec<String>) -> AppResult<()>;
    /// Take songs off, one row each. NotFound when the playlist is gone.
    async fn take(&self, playlist_id: &str, track_ids: Vec<String>) -> AppResult<()>;
}

/// What a pick came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Picked {
    /// The release group, its title and its artists' MusicBrainz ids.
    Group(String, String, Vec<String>),
    /// Nothing to ask for, and why.
    None(String),
    /// It's by an artist left out, who goes by another name in the lists.
    LeftOut(Why),
}

/// How an album left the queue without Lidarr being asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stray {
    /// Only listed in practice mode, or lost.
    Lost,
    /// The user took it off.
    TakenOff,
}

/// Lidarr, through the request path and the Get albums queue.
#[async_trait]
pub trait Getter: Send + Sync {
    /// Lidarr is set up (here or through a home side) and its check passed.
    fn ready(&self) -> bool;
    /// Until when practice mode only lists what it would get (unix seconds).
    fn practice_until(&self) -> Option<i64>;
    /// The artists to leave out, read now.
    async fn left_out(&self) -> AppResult<LeftOut>;
    /// Which release group to ask for, unless it's by someone `left` out.
    async fn pick(&self, artist: &str, album: &str, left: &LeftOut) -> AppResult<Picked>;
    /// Onto the Get albums queue (paced, most loved first).
    fn enqueue(&self, albums: Vec<QueuedGet>) -> AppResult<()>;
    /// Off that queue again, by release group. False when it isn't waiting
    /// there: Lidarr was asked already, or someone else queued it.
    fn unqueue(&self, release_group_id: &str) -> AppResult<bool>;
    /// The albums on the queue.
    fn waiting(&self) -> Vec<QueuedGet>;
    /// Takes the albums off that queue that are to be left out by now, and
    /// returns their release groups.
    fn unqueue_left_out(&self, left: &LeftOut) -> AppResult<Vec<String>>;
    /// Of the albums put on the queue, those that are neither waiting there
    /// nor were ever asked for, by release group id.
    fn strays(&self, release_group_ids: &[String]) -> HashMap<String, Stray>;
    /// Albums Lidarr refused once asked, by release group id: why.
    fn refused(&self) -> HashMap<String, String>;
}

/// Lidarr as the page shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LidarrState {
    pub ready: bool,
    pub practice_until: Option<i64>,
}

/// Everything the page shows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BringStatus {
    pub summary: Summary,
    pub lists: Vec<BroughtList>,
    pub albums: Vec<BringAlbum>,
    pub progress: Progress,
    pub lidarr: LidarrState,
    /// Likes and songs added the last time anything was sent.
    pub sent: Sent,
    /// Lists that lost too many songs to take them off without asking.
    pub leaving: Vec<leaving::LeavingAsk>,
}

/// What went to the server.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Sent {
    pub liked: u64,
    pub playlists_made: u64,
    pub songs_added: u64,
    /// Songs taken off because they left the account.
    pub removed: u64,
}

pub struct BringDeps {
    pub db: DbHandle,
    pub server: Arc<dyn Server>,
    pub getter: Arc<dyn Getter>,
    pub clock_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
}

#[derive(Clone)]
pub struct Bring {
    inner: Arc<BringDeps>,
    /// One send at a time.
    lock: Arc<tokio::sync::Mutex<()>>,
    /// One round of picking at a time, apart from sending: picking waits on
    /// MusicBrainz, and a file brought in meanwhile shouldn't.
    picking: Arc<tokio::sync::Mutex<()>>,
    wake: Arc<tokio::sync::Notify>,
    last: Arc<parking_lot::Mutex<Sent>>,
    /// When the page last tried to read who to leave out (unix ms).
    tried: Arc<parking_lot::Mutex<Option<i64>>>,
}

impl Bring {
    pub fn new(deps: BringDeps) -> Self {
        Self { inner: Arc::new(deps), lock: Default::default(), picking: Default::default(), wake: Default::default(), last: Default::default(), tried: Default::default() }
    }

    fn db(&self) -> &DbHandle {
        &self.inner.db
    }

    fn now(&self) -> i64 {
        (self.inner.clock_ms)()
    }

    /// Step 1 with a file: read it, then send what's found. The file is in
    /// once it's read: what the server didn't take goes again on the next
    /// look.
    pub async fn read(&self, path: PathBuf) -> AppResult<BringStatus> {
        let (db, now) = (self.db().clone(), self.now());
        tokio::task::spawn_blocking(move || read(&db, &path, now))
            .await
            .map_err(|e| AppError::Internal(format!("import task: {e}")))??;
        self.send_now().await;
        self.status().await
    }

    /// Nothing is sent while this is held.
    pub async fn quiet(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.lock.lock().await
    }

    /// The server keeps the connected account in step now: its albums leave
    /// the queue here, since the server asks for them.
    pub async fn leave_to_server(&self) -> AppResult<()> {
        let only = self.db().write_async(leave_to_server).await?;
        for a in only {
            if let Some(rg) = &a.release_group_id {
                self.inner.getter.unqueue(rg)?;
            }
            self.db().write_async(move |c| Ok(c.execute("DELETE FROM import_bring_albums WHERE key = ?1", [&a.key])?)).await?;
        }
        Ok(())
    }

    /// Send what was found, leaving what didn't go for the next look.
    async fn send_now(&self) {
        if let Err(e) = self.send().await {
            tracing::warn!("bring over: not everything reached the server, trying again soon: {}", e.message());
            self.poke();
        }
    }

    /// A source imported another way (a connected account): bring it over.
    pub async fn adopt(&self, source: &str) -> AppResult<BringStatus> {
        let (src, now) = (source.to_string(), self.now());
        let known: bool = self
            .db()
            .read_async({
                let src = src.clone();
                move |c| Ok(c.query_row("SELECT EXISTS (SELECT 1 FROM import_sources WHERE source = ?1)", [&src], |r| r.get(0))?)
            })
            .await?;
        if !known {
            return Err(AppError::Invalid("Nothing has come in from there yet.".into()));
        }
        self.db().write_async(move |c| mark_brought(c, &src, now)).await?;
        self.send_now().await;
        self.status().await
    }

    /// Send what's found and not sent yet; songs that arrived since their
    /// file was brought over as the settings say. A batch of likes or a
    /// playlist the server turns down doesn't hold up the rest: everything
    /// else goes, then the first refusal is returned and the next look tries
    /// again.
    pub async fn send(&self) -> AppResult<Sent> {
        let _g = self.lock.lock().await;
        let s = crate::settings::load(self.db());
        let (likes, lists) = (s.bring_like_arrivals, s.bring_fill_playlists);
        let explicit_ok = s.explicit_content == crate::settings::ExplicitContent::Allowed;
        // A later read of the account may have what only its data download
        // had before. Planned in the same go, so a read finishing in between
        // can't have a playlist made twice.
        let plan = self
            .db()
            .write_async(move |c| {
                let tx = c.transaction()?;
                hand_over(&tx, DOWNLOAD, ACCOUNT)?;
                let p = plan(&tx, likes, lists, explicit_ok)?;
                tx.commit()?;
                Ok(p)
            })
            .await?;
        let mut sent = Sent::default();
        let mut failed: Option<AppError> = None;
        for (target, ids) in plan.likes {
            match self.inner.server.like(ids.clone()).await {
                Ok(new) => {
                    sent.liked += ids.len() as u64;
                    self.db().write_async(move |c| record(c, &target, None, &ids, &new)).await?;
                }
                Err(e) => {
                    tracing::warn!(songs = ids.len(), "bring over: likes not sent: {}", e.message());
                    failed.get_or_insert(e);
                }
            }
        }
        for l in plan.lists {
            let ListPlan { target, name, playlist_id, add, has } = l;
            if let (Some(id), false) = (&playlist_id, has.is_empty()) {
                tracing::info!(playlist = %name, "bring over: the server has this playlist already, filling it");
                let (t, n, id) = (target.clone(), name.clone(), id.clone());
                self.db().write_async(move |c| record(c, &t, Some((&n, &id)), &has, &[])).await?;
                if add.is_empty() {
                    continue;
                }
            }
            match playlist_id {
                None => match self.inner.server.create(&fit_title(&name), add.clone()).await {
                    Ok(id) => {
                        sent.playlists_made += 1;
                        sent.songs_added += add.len() as u64;
                        self.db().write_async(move |c| record(c, &target, Some((&name, &id)), &add, &add)).await?;
                    }
                    Err(e) => {
                        tracing::warn!(playlist = %name, "bring over: playlist not made: {}", e.message());
                        failed.get_or_insert(e);
                    }
                },
                Some(id) => match self.inner.server.add(&id, add.clone()).await {
                    Ok(()) => {
                        sent.songs_added += add.len() as u64;
                        self.db().write_async(move |c| record(c, &target, None, &add, &add)).await?;
                    }
                    Err(AppError::NotFound(_)) => {
                        tracing::info!(playlist = %name, "bring over: the playlist was deleted, leaving it be");
                        self.db().write_async(move |c| mark_gone(c, &target)).await?;
                    }
                    Err(e) => {
                        tracing::warn!(playlist = %name, "bring over: songs not added: {}", e.message());
                        failed.get_or_insert(e);
                    }
                },
            }
        }
        if s.streaming_remove {
            for l in self.db().read_async(move |c| leaving::plan(c, explicit_ok)).await? {
                let gone = match (&l.playlist_id, l.take.is_empty()) {
                    (_, true) => Ok(()),
                    (None, _) => self.inner.server.unlike(l.take.clone()).await,
                    (Some(id), _) => self.inner.server.take(id, l.take.clone()).await,
                };
                match gone {
                    Ok(()) => {
                        if !l.take.is_empty() {
                            tracing::info!(songs = l.take.len(), liked = l.playlist_id.is_none(), "bring over: songs that left the account were taken off");
                        }
                        sent.removed += l.take.len() as u64;
                        self.db().write_async(move |c| leaving::done(c, &l)).await?;
                    }
                    Err(AppError::NotFound(_)) if l.playlist_id.is_some() => {
                        self.db()
                            .write_async(move |c| {
                                mark_gone(c, &l.target)?;
                                leaving::done(c, &l)
                            })
                            .await?;
                    }
                    Err(e) => {
                        tracing::warn!(list = %l.name, "bring over: songs not taken off: {}", e.message());
                        failed.get_or_insert(e);
                    }
                }
            }
        }
        if sent != Sent::default() {
            *self.last.lock() = sent;
        }
        let any_failed = failed.is_some();
        self.db().write_async(move |c| note_unsent(c, any_failed)).await?;
        match failed {
            Some(e) => Err(e),
            None => Ok(sent),
        }
    }

    /// Songs that left one of the account's lists, more than go without
    /// asking: take them off (`remove`), or leave them for good.
    pub async fn settle(&self, target: String, remove: bool) -> AppResult<BringStatus> {
        let explicit_ok = self.explicit_ok();
        self.db().write_async(move |c| if remove { leaving::agree(c, &target) } else { leaving::keep(c, &target, explicit_ok) }).await?;
        if remove {
            self.send_now().await;
        }
        self.status().await
    }

    fn explicit_ok(&self) -> bool {
        crate::settings::load(self.db()).explicit_content == crate::settings::ExplicitContent::Allowed
    }

    /// Reads who to leave out and keeps it. Asking for albums needs it read
    /// now: without it nothing is asked for.
    async fn read_left_out(&self) -> AppResult<LeftOut> {
        *self.tried.lock() = Some(self.now());
        let left = self.inner.getter.left_out().await?;
        let k = Known { at: self.now(), left: left.clone() };
        let json = serde_json::to_string(&k).map_err(|e| AppError::Internal(e.to_string()))?;
        let new = k.left;
        self.db()
            .write_async(move |c| {
                if known(c)?.is_some_and(|k| k.left != new) {
                    // Someone may not be left out any more: MusicBrainz's
                    // word on these is looked at again.
                    c.execute("DELETE FROM import_bring_albums WHERE state IN ('protected', 'blocked', 'have')", [])?;
                }
                crate::db::store::kv_set(c, LEFT_OUT, &json)
            })
            .await?;
        Ok(left)
    }

    /// Who to leave out, for showing the page: as last read when it can't be
    /// read again in a moment, and tried at most every few minutes.
    async fn left_out_known(&self) -> AppResult<LeftOut> {
        let last = self.db().read_async(known).await?;
        let recent = |at: i64| (0..LEFT_OUT_FOR_MS).contains(&(self.now() - at));
        let fresh = last.as_ref().is_some_and(|k| recent(k.at));
        let last = last.map(|k| k.left).unwrap_or_default();
        let tried = self.tried.lock().is_some_and(recent);
        if fresh || tried || !self.inner.getter.ready() || self.db().read_async(brought).await?.is_empty() {
            return Ok(last);
        }
        match tokio::time::timeout(LEFT_OUT_WAIT, self.read_left_out()).await {
            Ok(Ok(l)) => Ok(l),
            _ => Ok(last),
        }
    }

    /// Step 3: get albums.
    pub async fn get(&self, ask: Ask) -> AppResult<BringStatus> {
        if !self.inner.getter.ready() {
            return Err(AppError::Invalid("Set up Lidarr first.".into()));
        }
        // Read now, so an artist protected a moment ago is left out.
        let left = match self.read_left_out().await {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!("bring over: who to leave out isn't known: {}", e.message());
                return Err(AppError::Network(NO_LEFT_OUT.into()));
            }
        };
        let now = self.now();
        self.db()
            .write_async(move |c| {
                mark_wanted(c, &ask, &left, now)?;
                // Everything that goes first is asked for: later reads' new
                // albums come by themselves from here on.
                let rest = !matches!(ask, Ask::These(_)) && !albums(c, &left)?.iter().any(|a| a.state == AlbumState::Missing && a.group == Group::Main);
                if rest {
                    note_got_all(c, &brought(c)?)?;
                }
                Ok(())
            })
            .await?;
        self.poke();
        self.status().await
    }

    #[cfg(test)]
    pub(crate) async fn get_everything(&self) -> AppResult<BringStatus> {
        self.get(Ask::Main).await?;
        self.get(Ask::Singles).await
    }

    /// Albums a later read found missing, got like the rest once the user
    /// pressed Get (and `bringGetNew` is on). The one-song albums that were
    /// there when Get was pressed wait for their own Get. Returns how many.
    pub async fn get_new(&self) -> AppResult<usize> {
        if !crate::settings::load(self.db()).bring_get_new || !self.inner.getter.ready() {
            return Ok(0);
        }
        fn new(c: &Connection, left: &LeftOut) -> AppResult<Vec<String>> {
            let got = got_all(c)?;
            if got.is_empty() {
                return Ok(Vec::new());
            }
            let mine = album_keys_of(c, &got)?;
            let comes = |a: &BringAlbum| match a.group {
                _ if a.taken_off => false,
                Group::Main => true,
                Group::Single => !a.held,
                Group::Protected | Group::Blocked => false,
            };
            Ok(albums(c, left)?.into_iter().filter(|a| a.state == AlbumState::Missing && comes(a) && mine.contains(&a.key)).map(|a| a.key).collect())
        }
        if self.db().read_async(|c| new(c, &LeftOut::default())).await?.is_empty() {
            return Ok(0);
        }
        let left = self.read_left_out().await?;
        let now = self.now();
        let n = self
            .db()
            .write_async(move |c| {
                let keys = new(c, &left)?;
                let tx = c.transaction()?;
                for (i, a) in albums(&tx, &left)?.into_iter().filter(|a| keys.contains(&a.key)).enumerate() {
                    tx.execute(
                        "INSERT INTO import_bring_albums (key, artist, album, asked_at, state) VALUES (?1, ?2, ?3, ?4, 'picking')
                         ON CONFLICT (key) DO UPDATE SET asked_at = excluded.asked_at, state = 'picking'",
                        params![a.key, a.artist, a.album, now + i as i64],
                    )?;
                }
                tx.commit()?;
                Ok(keys.len())
            })
            .await?;
        if n > 0 {
            tracing::info!(albums = n, "bring over: new albums from a later read are on their way");
        }
        Ok(n)
    }

    /// Albums asked for with the rest that nothing wants any more (the song
    /// came with another album, or was taken off the list) aren't got: they
    /// leave the list if Lidarr wasn't asked yet. Returns how many.
    pub async fn drop_unwanted(&self) -> AppResult<usize> {
        let waiting: Vec<BringAlbum> = self
            .db()
            .read_async(|c| {
                Ok(albums(c, &LeftOut::default())?
                    .into_iter()
                    .filter(|a| a.unwanted() && !a.by_hand && matches!(a.state, AlbumState::Picking | AlbumState::Asked))
                    .collect())
            })
            .await?;
        let mut gone = Vec::new();
        for a in waiting {
            let off = match (&a.state, &a.release_group_id) {
                (AlbumState::Picking, _) => true,
                (_, Some(rg)) => self.inner.getter.unqueue(rg)?,
                _ => false,
            };
            if off {
                gone.push(a.key);
            }
        }
        let n = gone.len();
        if n > 0 {
            tracing::info!(albums = n, "bring over: albums nothing wants any more were taken off the list");
            self.db()
                .write_async(move |c| {
                    for k in &gone {
                        c.execute("DELETE FROM import_bring_albums WHERE key = ?1", [k])?;
                    }
                    Ok(())
                })
                .await?;
        }
        Ok(n)
    }

    /// What became of the albums on the queue: one Lidarr refused is kept as
    /// not found, one the user took off goes back to not asked for, and one
    /// that left without being asked for (it was only listed in practice
    /// mode) is picked again once practice is over, which looks again at who
    /// to leave out. Returns how many are.
    pub async fn follow_up(&self) -> AppResult<usize> {
        // From before what the user took off was kept: nothing says who took
        // these off, so they wait for Get.
        let unsure = !self.db().read_async(|c| Ok(crate::db::store::kv_get(c, KNOWS_OFF)?.is_some())).await?;
        let refused = self.inner.getter.refused();
        let asked: Vec<(String, String)> = self
            .db()
            .read_async(|c| {
                Ok(albums(c, &LeftOut::default())?
                    .into_iter()
                    .filter(|a| a.state == AlbumState::Asked)
                    .filter_map(|a| Some((a.key, a.release_group_id?.to_ascii_lowercase())))
                    .collect())
            })
            .await?;
        let ids: Vec<String> = asked.iter().map(|a| a.1.clone()).collect();
        let strays = self.inner.getter.strays(&ids);
        let practice = self.inner.getter.practice_until().is_some();
        let (mut again, mut not_found, mut off) = (Vec::new(), Vec::new(), Vec::new());
        for (key, rg) in asked {
            if let Some(why) = refused.get(&rg) {
                not_found.push((key, format!("{NOT_FOUND}. {why}")));
                continue;
            }
            match strays.get(&rg) {
                Some(Stray::TakenOff) => off.push(key),
                Some(Stray::Lost) if unsure => off.push(key),
                Some(Stray::Lost) if !practice => again.push(key),
                _ => {}
            }
        }
        let n = again.len();
        if unsure || n > 0 || !not_found.is_empty() || !off.is_empty() {
            self.db()
                .write_async(move |c| {
                    crate::db::store::kv_set(c, KNOWS_OFF, "1")?;
                    for k in &again {
                        pick_again(c, k)?;
                    }
                    for (k, why) in &not_found {
                        set_album(c, k, AlbumState::NotFound, None, Some(why))?;
                    }
                    for k in &off {
                        c.execute("UPDATE import_bring_albums SET state = ?2 WHERE key = ?1", params![k, TAKEN_OFF])?;
                    }
                    Ok(())
                })
                .await?;
        }
        Ok(n)
    }

    /// Albums on the queue by someone protected or blocked since are taken
    /// off it and picked again, which leaves them out. (The queue looks once
    /// more itself, right before asking.) Returns how many.
    pub async fn guard(&self) -> AppResult<usize> {
        let waiting = self.db().read_async(|c| Ok(c.query_row("SELECT EXISTS (SELECT 1 FROM import_bring_albums WHERE state IN ('asked', ?1))", [ASKED_BY_HAND], |r| r.get::<_, bool>(0))?)).await?;
        if !waiting || !self.inner.getter.ready() {
            return Ok(0);
        }
        let left = self.read_left_out().await?;
        let held = self.guard_held(&left).await?;
        let off = self.inner.getter.unqueue_left_out(&left)?;
        let n = off.len();
        if n > 0 {
            tracing::info!(albums = n, "bring over: taken off the queue, their artists are left out now");
            self.db()
                .write_async(move |c| {
                    for rg in &off {
                        let mut st = c.prepare_cached("SELECT key FROM import_bring_albums WHERE state IN ('asked', ?2) AND lower(release_group_id) = lower(?1)")?;
                        let keys: Vec<String> = st.query_map(params![rg, ASKED_BY_HAND], |r| r.get(0))?.collect::<Result<_, _>>()?;
                        for k in &keys {
                            pick_again(c, k)?;
                        }
                    }
                    Ok(())
                })
                .await?;
        }
        Ok(n + held)
    }

    /// [`LeftOut::has_already`], looked up now.
    async fn has_already(&self, left: &LeftOut, artist: &str, also: &[String], ids: &[String], titles: &[&str]) -> AppResult<bool> {
        if left.kept.is_empty() {
            return Ok(false);
        }
        let (left, artist, also, ids) = (left.clone(), artist.to_string(), also.to_vec(), ids.to_vec());
        let titles: Vec<String> = titles.iter().map(|t| t.to_string()).collect();
        self.db()
            .read_async(move |c| left.has_already(c, &artist, &also, &ids, &titles.iter().map(String::as_str).collect::<Vec<_>>()))
            .await
    }

    /// The other artists the albums waiting are credited to, by key. Only
    /// looked up when someone's files are left alone.
    async fn also_credited(&self, left: &LeftOut, waiting: &[ToPick]) -> AppResult<HashMap<String, Vec<String>>> {
        if left.kept.is_empty() || waiting.is_empty() {
            return Ok(HashMap::new());
        }
        self.db().read_async(|c| Ok(albums(c, &LeftOut::default())?.into_iter().filter(|a| !a.also.is_empty()).map(|a| (a.key, a.also)).collect())).await
    }

    /// Albums still on the queue that the library has something of by now,
    /// by an artist whose own files are left alone: taken off it. One Lidarr
    /// was asked for already isn't on the queue any more, so what arrives
    /// from it doesn't count against it. Returns how many.
    async fn guard_held(&self, left: &LeftOut) -> AppResult<usize> {
        if left.kept.is_empty() {
            return Ok(0);
        }
        let (l, waiting) = (left.clone(), self.inner.getter.waiting());
        if waiting.is_empty() {
            return Ok(0);
        }
        let held: Vec<(String, String)> = self
            .db()
            .read_async(move |c| {
                let mut out = Vec::new();
                for a in albums(c, &LeftOut::default())? {
                    let Some(rg) = a.release_group_id.filter(|_| matches!(a.state, AlbumState::Asked | AlbumState::Here)) else { continue };
                    let Some(q) = waiting.iter().find(|q| q.release_group_id.eq_ignore_ascii_case(&rg)) else { continue };
                    if l.has_already(c, &a.artist, &a.also, &q.credits, &[&a.album, &q.title])? {
                        out.push((a.key, rg));
                    }
                }
                Ok(out)
            })
            .await?;
        let mut n = 0;
        for (key, rg) in held {
            if self.inner.getter.unqueue(&rg)? {
                self.db().write_async(move |c| leave_out(c, &key, Why::Have)).await?;
                n += 1;
            }
        }
        Ok(n)
    }

    /// Picks the albums waiting for MusicBrainz and queues them. Stops when
    /// MusicBrainz or Lidarr can't be reached (the next pass carries on).
    pub async fn pick_pending(&self) -> AppResult<usize> {
        let _g = self.picking.lock().await;
        if !self.inner.getter.ready() {
            return Ok(0);
        }
        let waiting = self.db().read_async(picking).await?;
        if waiting.is_empty() {
            return Ok(0);
        }
        let left = match self.read_left_out().await {
            Ok(l) => l,
            Err(e) => {
                tracing::info!("bring over: picking waits until it's known who to leave out ({})", e.message());
                return Ok(0);
            }
        };
        let hand = left.by_hand();
        let also = self.also_credited(&left, &waiting).await?;
        let mut queued = 0;
        for ToPick { key, artist, album, by_hand } in waiting.into_iter().take(PICKS_PER_PASS) {
            let left = if by_hand { &hand } else { &left };
            if let Some(why) = left.by_name(&artist) {
                self.db().write_async(move |c| leave_out(c, &key, why)).await?;
                continue;
            }
            let also = also.get(&key).cloned().unwrap_or_default();
            if self.has_already(left, &artist, &also, &[], &[&album]).await? {
                self.db().write_async(move |c| leave_out(c, &key, Why::Have)).await?;
                continue;
            }
            match self.inner.getter.pick(&artist, &album, left).await {
                // MusicBrainz may know it by another title, or as someone's
                // whose files are left alone.
                Ok(Picked::Group(_, title, credits)) if self.has_already(left, &artist, &also, &credits, &[&title, &album]).await? => {
                    tracing::info!(%album, "bring over: the library has some of it, so it's left alone");
                    self.db().write_async(move |c| leave_out(c, &key, Why::Have)).await?;
                }
                Ok(Picked::Group(rg, title, credits)) => {
                    self.inner.getter.enqueue(vec![QueuedGet {
                        release_group_id: rg.clone(),
                        title,
                        artist: artist.clone(),
                        artist_mbid: None,
                        artist_id: None,
                        by_hand,
                        credits,
                    }])?;
                    self.db().write_async(move |c| set_album(c, &key, AlbumState::Asked, Some(&rg), None)).await?;
                    queued += 1;
                }
                Ok(Picked::LeftOut(why)) => {
                    tracing::info!(%album, "bring over: by an artist left out ({})", why.as_str());
                    self.db().write_async(move |c| leave_out(c, &key, why)).await?;
                }
                Ok(Picked::None(why)) => {
                    tracing::info!(%album, "bring over: nothing to ask for ({why})");
                    let reason = format!("{NOT_FOUND}. {why}");
                    self.db().write_async(move |c| set_album(c, &key, AlbumState::NotFound, None, Some(&reason))).await?;
                }
                Err(e) if matches!(e.kind(), "network" | "server") => {
                    tracing::info!("bring over: picking paused ({})", e.message());
                    break;
                }
                Err(e) => {
                    let reason = format!("{NOT_FOUND}. {}", e.message());
                    self.db().write_async(move |c| set_album(c, &key, AlbumState::NotFound, None, Some(&reason))).await?;
                }
            }
        }
        Ok(queued)
    }

    /// The library changed: look for the missing songs again and send what
    /// arrived. Returns how many songs turned up.
    pub async fn catch_up(&self) -> AppResult<usize> {
        let (db, now) = (self.db().clone(), self.now());
        let ranks = db.source_ranks();
        let found = db.write_async(move |c| rematch(c, ranks, now)).await?;
        if found > 0 {
            self.send().await?;
        }
        Ok(found)
    }

    pub async fn status(&self) -> AppResult<BringStatus> {
        let refused = self.inner.getter.refused();
        let (asking, explicit_ok) = (crate::settings::load(self.db()).streaming_remove, self.explicit_ok());
        let left = self.left_out_known().await?;
        let mut st = self
            .db()
            .read_async(move |c| {
                let leaving = if asking { leaving::asks(c, explicit_ok)? } else { Vec::new() };
                Ok(BringStatus { summary: summary(c)?, lists: lists(c)?, albums: albums(c, &left)?, leaving, ..Default::default() })
            })
            .await?;
        for a in &mut st.albums {
            if a.state != AlbumState::Asked {
                continue;
            }
            if let Some(why) = a.release_group_id.as_ref().and_then(|rg| refused.get(&rg.to_ascii_lowercase())) {
                a.state = AlbumState::NotFound;
                a.reason = Some(format!("{NOT_FOUND}. {why}"));
            }
        }
        st.progress = progress(&st.albums);
        st.lidarr = LidarrState { ready: self.inner.getter.ready(), practice_until: self.inner.getter.practice_until() };
        st.sent = *self.last.lock();
        Ok(st)
    }

    /// Albums waiting to be looked up on MusicBrainz.
    pub async fn looking_up(&self) -> AppResult<usize> {
        Ok(self.db().read_async(picking).await?.len())
    }

    /// Look soon (the library changed, albums were asked for).
    pub fn poke(&self) {
        self.wake.notify_one();
    }

    /// One look: catch up with the library, get albums a later read added,
    /// pick what's waiting, and send what's found and not sent yet (a later
    /// read's new songs, and what an earlier send didn't get to the server).
    pub async fn pass(&self) {
        // The library first, so an album that just arrived is never asked for.
        if let Err(e) = self.catch_up().await {
            tracing::warn!("bring over: catching up: {e}");
        }
        if let Err(e) = self.follow_up().await {
            tracing::warn!("bring over: albums on the queue: {e}");
        }
        if let Err(e) = self.guard().await {
            tracing::warn!("bring over: who to leave out: {e}");
        }
        if let Err(e) = self.drop_unwanted().await {
            tracing::warn!("bring over: albums not wanted any more: {e}");
        }
        if let Err(e) = self.get_new().await {
            tracing::warn!("bring over: new albums: {e}");
        }
        if let Err(e) = self.pick_pending().await {
            tracing::warn!("bring over: picking: {e}");
        }
        if let Err(e) = self.send().await {
            tracing::warn!("bring over: sending: {e}");
        }
    }
}

/// While Platter is open: a look every [`LOOK_EVERY`], or soon after a poke.
pub async fn watch(b: Bring) {
    tokio::time::sleep(Duration::from_secs(60)).await;
    loop {
        let any = b.db().read_async(|c| Ok(!brought(c)?.is_empty())).await.unwrap_or(false);
        if any {
            b.pass().await;
        }
        tokio::select! {
            _ = tokio::time::sleep(LOOK_EVERY) => {}
            _ = b.wake.notified() => {
                // Library changes come in bursts during a sync.
                tokio::time::sleep(Duration::from_secs(20)).await;
            }
        }
    }
}

// ------------------------------------------------------------------ the app's parts

/// Likes and playlists through the app's queues.
pub struct AppServer {
    pub likes: crate::likes::Likes,
    pub playlists: crate::playlists::Playlists,
}

#[async_trait]
impl Server for AppServer {
    async fn like(&self, track_ids: Vec<String>) -> AppResult<Vec<String>> {
        self.likes.set(track_ids, true).await
    }

    async fn unlike(&self, track_ids: Vec<String>) -> AppResult<()> {
        self.likes.set(track_ids, false).await.map(|_| ())
    }

    async fn create(&self, name: &str, track_ids: Vec<String>) -> AppResult<String> {
        Ok(self.playlists.create(Some(name.to_string()), track_ids).await?.id)
    }

    async fn add(&self, playlist_id: &str, track_ids: Vec<String>) -> AppResult<()> {
        self.playlists.add(playlist_id.to_string(), track_ids, crate::db::playlists::Place::End).await.map(|_| ())
    }

    async fn take(&self, playlist_id: &str, track_ids: Vec<String>) -> AppResult<()> {
        self.playlists.take(playlist_id.to_string(), track_ids).await
    }
}

/// Lidarr's request path and the Get albums queue.
pub struct AppGetter {
    pub lidarr: crate::lidarr::Lidarr,
    pub waves: crate::lidarr::waves::Waves,
}

#[async_trait]
impl Getter for AppGetter {
    fn ready(&self) -> bool {
        self.lidarr.status().ready
    }

    fn practice_until(&self) -> Option<i64> {
        if self.lidarr.practice_active() { self.lidarr.practice_until() } else { None }
    }

    async fn left_out(&self) -> AppResult<LeftOut> {
        LeftOut::read(&self.lidarr).await
    }

    async fn pick(&self, artist: &str, album: &str, left: &LeftOut) -> AppResult<Picked> {
        let p = self.lidarr.pick(artist, None, album, false, None).await?;
        if let Some(why) = p.group.as_ref().and_then(|g| left.by_id(&g.id, g.credit.iter().map(|a| a.id.as_str()))) {
            return Ok(Picked::LeftOut(why));
        }
        Ok(match p.group {
            Some(g) => Picked::Group(g.id, g.title, g.credit.into_iter().map(|a| a.id).collect()),
            None => Picked::None(p.reason.unwrap_or_else(|| "MusicBrainz has no official release of it.".into())),
        })
    }

    fn enqueue(&self, albums: Vec<QueuedGet>) -> AppResult<()> {
        self.waves.enqueue_for(albums, "Bring music over").map(|_| ())
    }

    fn unqueue(&self, release_group_id: &str) -> AppResult<bool> {
        self.waves.take_back_get(release_group_id)
    }

    fn waiting(&self) -> Vec<QueuedGet> {
        self.waves.state().queued
    }

    fn unqueue_left_out(&self, left: &LeftOut) -> AppResult<Vec<String>> {
        self.waves.take_back_left_out(left)
    }

    fn strays(&self, release_group_ids: &[String]) -> HashMap<String, Stray> {
        self.waves.strays(release_group_ids).into_iter().map(|(rg, off)| (rg, if off { Stray::TakenOff } else { Stray::Lost })).collect()
    }

    fn refused(&self) -> HashMap<String, String> {
        self.waves
            .state()
            .needs_you
            .into_iter()
            .filter_map(|n| n.get.map(|g| (g.release_group_id.to_ascii_lowercase(), n.reason)))
            .collect()
    }
}

/// Where Lidarr probably is, best first: the Plex server's machine on
/// Lidarr's usual port (a plex.direct name gives its address), then this
/// computer.
pub fn lidarr_guesses(plex_url: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(host) = plex_url.and_then(|u| url::Url::parse(u).ok()).and_then(|u| u.host_str().map(str::to_string)) {
        let host = match host.strip_suffix(".plex.direct") {
            Some(rest) => {
                let first = rest.split('.').next().unwrap_or_default().replace('-', ".");
                first.parse::<std::net::Ipv4Addr>().ok().map(|ip| ip.to_string())
            }
            None => Some(host),
        };
        // Only an address at home: the key never goes over the internet unasked.
        if let Some(h) = host.filter(|h| crate::lidarr::paths::is_private_host(h)) {
            out.push(format!("http://{h}:8686"));
        }
    }
    let local = "http://localhost:8686".to_string();
    if !out.contains(&local) {
        out.push(local);
    }
    out
}

/// A dropped file's name, safe as a file name here: its last part, with
/// anything a file system might refuse replaced. Its extension is kept, as
/// that's how the file is read.
pub fn safe_file_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = last.chars().map(|c| if c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') { c } else { '_' }).collect();
    let clean = clean.trim().trim_start_matches('.').to_string();
    if clean.is_empty() {
        return "dropped".into();
    }
    match clean.rsplit_once('.') {
        Some((stem, ext)) if clean.chars().count() > 120 => format!("{}.{}", stem.chars().take(100).collect::<String>(), ext.chars().take(10).collect::<String>()),
        _ => clean,
    }
}
