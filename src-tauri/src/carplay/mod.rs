//! CarPlay: Platter on the car's screen.
//!
//! The car only gets Apple's templates: a tab bar of lists, and the shared
//! Now Playing screen (fed by the same session as the lock screen). This
//! module builds the lists from the library cache; `ios.rs` turns them into
//! templates and plays what is picked.

use std::collections::HashSet;

use rusqlite::Connection;

use crate::audio::events::PlayerStatus;
use crate::audio::queue::{QueueView, Repeat};
use crate::audio::source::{ContextKind, PlayContext};
use crate::db::queries;
use crate::downloads::store::{self as dl_store, ItemKind};
use crate::db::types::{AlbumSort, ArtistSort, HomeItem};
use crate::error::AppResult;
use crate::plex::types::{Health, HealthStatus};
pub use crate::plex::state::SavedSignIn;

/// Most rows one CarPlay list shows; cars allow 100 to 500, and a long list
/// is hard to use while driving anyway.
pub const LIST_MAX: usize = 100;
/// Rows every car shows: some cut any list to 12 while driving, and the
/// fewest a list may be given room for.
pub const LIST_SHORT: usize = 12;
/// Most rows a list pages through: more releases by one artist, or
/// playlists, than anyone has.
const ROWS_MAX: usize = 2000;

/// One row on the car's screen.
#[derive(Debug, Clone, PartialEq)]
pub struct CarItem {
    pub title: String,
    pub subtitle: Option<String>,
    /// The server's image path, fetched through the art cache.
    pub thumb: Option<String>,
    pub action: CarAction,
}

/// What a row does when picked.
#[derive(Debug, Clone, PartialEq)]
pub enum CarAction {
    /// Start this album, playlist, artist or mix from the top.
    Play(PlayContext),
    /// Start it shuffled.
    Shuffle(PlayContext),
    /// Play it from this song: a song in an opened list (its track id, and
    /// its place in the list, so a song that's in it twice starts at the
    /// right copy).
    PlayFrom { context: PlayContext, track_id: String, index: usize },
    /// An opened list's own Play (or Shuffle) row: plays like
    /// [`CarAction::Play`] but is never the row marked as playing (the song
    /// playing is).
    Start { context: PlayContext, shuffle: bool },
    /// Play this song within its album: a song found by searching.
    PlaySong { album_id: String, track_id: String },
    /// Shuffle every song: the songs are drawn when it's picked.
    ShuffleLibrary,
    /// Open another list.
    Open(CarList),
    /// Open the car's search.
    Search,
    /// Show another page of this list in place of the one showing, so a
    /// long list never goes deeper than the car allows.
    /// `room` is the rows the pages were laid out for, so a page number
    /// means the same rows when the car's limit changes in between.
    Turn { list: CarList, page: usize, room: usize },
    /// Play this queue entry (its item id) now: a row in Up next.
    Jump(String),
    /// A message, not a choice: picking it does nothing.
    Info,
}

/// The lists the car can open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CarList {
    RecentlyPlayed,
    RecentlyAdded,
    Playlists,
    Albums,
    Artists,
    Mixes,
    Downloaded,
    /// One artist: Popular, then everything they put out, newest first, a
    /// page at a time when it's longer than the car shows.
    Artist { id: String, name: String },
    /// An album, playlist, mix or Liked songs, opened: Play and Shuffle,
    /// then its songs.
    Songs { kind: ContextKind, id: String, title: String },
}

impl CarList {
    pub fn title(&self) -> &str {
        match self {
            CarList::RecentlyPlayed => "Recently played",
            CarList::RecentlyAdded => "Recently added",
            CarList::Playlists => "Playlists",
            CarList::Albums => "Albums",
            CarList::Artists => "Artists",
            CarList::Mixes => "Made for you",
            CarList::Downloaded => "Downloaded",
            CarList::Artist { name, .. } => name,
            CarList::Songs { title, .. } => title,
        }
    }
}

/// Opens an album, playlist, mix or Liked songs to its songs.
fn songs(kind: ContextKind, id: &str, title: &str) -> CarAction {
    CarAction::Open(CarList::Songs { kind, id: id.to_string(), title: title.to_string() })
}

fn play(kind: ContextKind, id: &str) -> CarAction {
    CarAction::Play(PlayContext {
        kind,
        id: Some(id.to_string()),
        track_ids: None,
    })
}

fn open(list: CarList) -> CarItem {
    CarItem {
        title: list.title().to_string(),
        subtitle: None,
        thumb: None,
        action: CarAction::Open(list),
    }
}

/// Most covers one row of covers shows (CarPlay's image row holds 8).
pub const COVERS_MAX: usize = 8;
/// Songs "Shuffle my library" starts with; the queue tops up from there.
pub const SHUFFLE_MAX: usize = 500;
/// Mixes on Home.
pub const MIXES_MAX: usize = 12;

/// A titled group of rows.
#[derive(Debug, Clone, PartialEq)]
pub struct CarSection {
    pub header: Option<String>,
    pub rows: Vec<CarRow>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CarRow {
    Item(CarItem),
    /// One row of covers under a title; each cover plays its item.
    Covers { title: String, items: Vec<CarItem> },
}

/// The Home tab, as you'd use it in a car: shuffle everything or play your
/// likes in one tap, then what you played lately as covers, then your
/// mixes, then the longer lists. All of it fits a car that shows `room`
/// rows: mixes past that are behind a row of their own.
pub fn home_sections(c: &Connection, room: usize) -> AppResult<Vec<CarSection>> {
    let mut first = Vec::new();
    if has_songs(c)? {
        first.push(CarRow::Item(shuffle_library()));
    }
    first.push(CarRow::Item(liked_item()));
    let mut out = vec![CarSection { header: None, rows: first }];
    let recent: Vec<CarItem> = queries::recently_played(c, COVERS_MAX * 2)?
        .into_iter()
        .filter(|h| !matches!(h, HomeItem::Artist { .. }))
        .map(home_item)
        .take(COVERS_MAX)
        .collect();
    if !recent.is_empty() {
        out.push(CarSection {
            header: None,
            rows: vec![CarRow::Covers { title: "Jump back in".into(), items: recent }],
        });
    }
    let mut mixes = mixes(c)?;
    if !mixes.is_empty() {
        // The rows so far, and the two under More.
        let used = out.iter().map(|s| s.rows.len()).sum::<usize>() + 2;
        let fit = room.max(LIST_SHORT).saturating_sub(used).min(MIXES_MAX);
        if mixes.len() > fit {
            let all = format!("{} in all", mixes.len());
            mixes.truncate(fit - 1);
            mixes.push(CarItem { title: "All mixes".into(), subtitle: Some(all), ..open(CarList::Mixes) });
        }
        out.push(CarSection { header: Some("Made for you".into()), rows: mixes.into_iter().map(CarRow::Item).collect() });
    }
    out.push(CarSection {
        header: Some("More".into()),
        rows: vec![CarRow::Item(open(CarList::RecentlyPlayed)), CarRow::Item(open(CarList::RecentlyAdded))],
    });
    Ok(out)
}

fn liked_item() -> CarItem {
    CarItem {
        title: "Liked songs".to_string(),
        subtitle: None,
        thumb: None,
        action: songs(ContextKind::Liked, "liked", "Liked songs"),
    }
}

fn has_songs(c: &Connection) -> AppResult<bool> {
    Ok(c.query_row("SELECT EXISTS (SELECT 1 FROM tracks)", [], |r| r.get(0))?)
}

fn shuffle_library() -> CarItem {
    CarItem { title: "Shuffle my library".into(), subtitle: None, thumb: None, action: CarAction::ShuffleLibrary }
}

/// What "Shuffle my library" plays: a fresh random draw of every song (at
/// most [`SHUFFLE_MAX`]), for the player to shuffle and top up.
pub fn shuffle_library_context(c: &Connection) -> AppResult<PlayContext> {
    let mut st = c.prepare_cached("SELECT id FROM tracks ORDER BY random() LIMIT ?1")?;
    let ids = st.query_map([SHUFFLE_MAX as i64], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
    Ok(PlayContext { kind: ContextKind::Tracks, id: None, track_ids: Some(ids) })
}

/// The made-for-you mixes (Daily Mixes, the daylist, Discover...), in their
/// shelf order.
fn mixes(c: &Connection) -> AppResult<Vec<CarItem>> {
    Ok(crate::mixes::store::all(c)?
        .into_iter()
        .map(|(m, _, _)| CarItem {
            thumb: m.art.clone().or_else(|| m.covers.first().cloned()),
            subtitle: (!m.description.is_empty()).then(|| m.description.clone()),
            action: songs(ContextKind::Mix, &m.id, &m.title),
            title: m.title,
        })
        .collect())
}

/// The Library tab. `search`: this car can search.
pub fn library(search: bool) -> Vec<CarItem> {
    let mut out = Vec::new();
    if search {
        out.push(CarItem { title: "Search".into(), subtitle: None, thumb: None, action: CarAction::Search });
    }
    out.extend([liked_item(), open(CarList::Playlists), open(CarList::Albums), open(CarList::Artists)]);
    out
}

/// With no signal: what's kept, and whether the rest is left out ("Show
/// downloads only when offline") or shown as needing a connection.
#[derive(Debug, Clone, Default)]
pub struct Offline {
    pub kept: Kept,
    pub only: bool,
}

/// How a list is laid out.
#[derive(Debug, Clone, Default)]
pub struct View {
    /// The rating that counts as liked (Settings).
    pub liked_min: f64,
    /// Rows the car shows.
    pub room: usize,
    pub offline: Option<Offline>,
}

impl View {
    fn room(&self) -> usize {
        self.room.clamp(LIST_SHORT, LIST_MAX)
    }

    /// The rows as they show with or without a signal. Before a list is cut
    /// into pages, so no page comes out short or empty.
    fn filter(&self, rows: Vec<CarItem>) -> Vec<CarItem> {
        match &self.offline {
            Some(o) => offline_rows(rows, &o.kept, o.only),
            None => rows,
        }
    }

    /// Whether a row stays, for lists that keep more than the rows.
    fn row(&self, row: CarItem) -> Option<CarItem> {
        self.filter(vec![row]).pop()
    }
}

/// A page of one of the lists a row opens. Every list longer than the car
/// shows turns its pages in place.
pub fn page(c: &Connection, which: &CarList, view: &View, page: usize) -> AppResult<Vec<CarItem>> {
    let plain = |rows: Vec<CarItem>, names: (&str, &str)| paged(which, view, Vec::new(), rows, None, page, names);
    Ok(match which {
        CarList::RecentlyPlayed => plain(queries::recently_played(c, RECENT_MAX)?.into_iter().map(home_item).collect(), ("Newer", "Older")),
        CarList::RecentlyAdded => plain(queries::recently_added(c, RECENT_MAX)?.into_iter().map(album_item).collect(), ("Newer", "Older")),
        // In the phone Library's order.
        CarList::Playlists => plain(queries::library_playlists(c, ROWS_MAX)?.into_iter().map(playlist_item).collect(), BACK_MORE),
        CarList::Mixes => plain(mixes(c)?, BACK_MORE),
        CarList::Downloaded => plain(downloads(c)?, BACK_MORE),
        CarList::Albums => {
            let albums = every(|off| Ok(queries::albums(c, AlbumSort::Name, off, PAGE_READ, None)?.items))?;
            let rows = albums.into_iter().filter_map(|a| Some((filing(&a.sort_title), view.row(album_item(a))?))).collect();
            a_to_z(which, rows, ("album", "albums"), page, view.room())
        }
        CarList::Artists => {
            let artists = every(|off| Ok(queries::artists(c, ArtistSort::Name, off, PAGE_READ)?.items))?;
            let rows = artists.into_iter().filter_map(|a| Some((filing(&a.sort_title), view.row(artist_item(a))?))).collect();
            a_to_z(which, rows, ("artist", "artists"), page, view.room())
        }
        CarList::Artist { id, .. } => artist(c, which, id, view, page)?,
        CarList::Songs { kind, id, .. } => songs_list(c, which, *kind, id, view, page)?,
    })
}

/// How far back the recent lists go.
const RECENT_MAX: usize = 200;
/// What the rows that turn a list's pages are called: back, and on.
const BACK_MORE: (&str, &str) = ("Back", "More");

/// A page of a list: its own first rows (`head`) on the first page or a row
/// back on the others, the rows, and a row on to the rest. `tail` is a last
/// row that isn't one of the list's things. Short of rows but not of a
/// signal, it says nothing; the car shows its own empty text.
fn paged(
    which: &CarList,
    view: &View,
    head: Vec<CarItem>,
    rows: Vec<CarItem>,
    tail: Option<CarItem>,
    page: usize,
    (back, on): (&str, &str),
) -> Vec<CarItem> {
    let room = view.room();
    let head = view.filter(head);
    let mut rows = view.filter(rows);
    let things = rows.len();
    rows.extend(tail.and_then(|t| view.row(t)));
    let starts = page_starts(rows.len(), room, head.len());
    let page = page.min(starts.len() - 1);
    let end = starts.get(page + 1).copied().unwrap_or(rows.len());
    let turn = |title: &str, subtitle, page| CarItem {
        title: title.to_string(),
        subtitle,
        thumb: None,
        action: CarAction::Turn { list: which.clone(), page, room },
    };
    let mut out = if page == 0 { head } else { vec![turn(back, None, page - 1)] };
    let more = rows.len() > end;
    let left = things.saturating_sub(end);
    out.extend(rows.drain(starts[page]..end));
    if more {
        out.push(turn(on, (left > 0).then(|| format!("{left} more")), page + 1));
    }
    out
}

/// Rows read from the library at a time.
const PAGE_READ: u32 = 500;

/// Every row a paged read gives, `read` taking the offset.
fn every<T>(mut read: impl FnMut(u32) -> AppResult<Vec<T>>) -> AppResult<Vec<T>> {
    let mut out = Vec::new();
    loop {
        let got = read(out.len() as u32)?;
        let done = got.len() < PAGE_READ as usize;
        out.extend(got);
        if done {
            return Ok(out);
        }
    }
}

/// Where a name files: the letter (its first letter without accents, or #
/// for numbers, symbols and other scripts) and the name to sort by within
/// it (from that first letter on, without accents or case).
fn filing(sort_title: &str) -> (char, String) {
    use unicode_normalization::UnicodeNormalization;
    use unicode_normalization::char::is_combining_mark;
    let key: String = sort_title
        .nfd()
        .skip_while(|c| !c.is_alphanumeric())
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .collect();
    let letter = match key.chars().next().map(|c| c.to_ascii_uppercase()) {
        Some(c) if c.is_ascii_uppercase() => c,
        _ => '#',
    };
    (letter, key)
}

/// A run of letters on an A to Z list, and where its rows are.
#[derive(Debug)]
struct Letters {
    first: char,
    /// The last letter in the run other than #.
    last: Option<char>,
    hash: bool,
    start: usize,
    end: usize,
}

impl Letters {
    fn label(&self) -> String {
        let letters = match self.last {
            Some(last) if last == self.first => last.to_string(),
            Some(last) => format!("{} to {last}", self.first),
            None => return "#".to_string(),
        };
        if self.hash { format!("{letters} and #") } else { letters }
    }
}

/// Rows grouped into at most `room` runs of letters, each as even as whole
/// letters allow; one run per letter when there's room.
fn letter_runs(letters: &[char], room: usize) -> Vec<Letters> {
    let mut buckets: Vec<(char, usize, usize)> = Vec::new();
    for (i, l) in letters.iter().enumerate() {
        match buckets.last_mut() {
            Some((b, _, end)) if b == l => *end = i + 1,
            _ => buckets.push((*l, i, i + 1)),
        }
    }
    if buckets.len() <= room {
        return runs_of(&buckets, 1, false);
    }
    // A run closes before a letter that would take it past its share, so a
    // big letter doesn't swallow a small one next to it; when that needs
    // more rows than the car has, runs just fill to their share.
    let target = letters.len().div_ceil(room);
    let tidy = runs_of(&buckets, target, true);
    if tidy.len() <= room { tidy } else { runs_of(&buckets, target, false) }
}

fn runs_of(buckets: &[(char, usize, usize)], target: usize, tidy: bool) -> Vec<Letters> {
    let mut runs: Vec<Letters> = Vec::new();
    for &(l, start, end) in buckets {
        let open = runs.last().is_some_and(|r| {
            let size = r.end - r.start;
            size < target && (!tidy || size + (end - start) <= target)
        });
        let run = match runs.last_mut() {
            Some(r) if open => r,
            _ => {
                runs.push(Letters { first: l, last: None, hash: false, start, end });
                runs.last_mut().expect("just pushed")
            }
        };
        run.end = end;
        if l == '#' {
            run.hash = true;
        } else {
            run.last = Some(l);
        }
    }
    runs
}

/// Every album or artist, A to Z (numbers and symbols under # at the end).
/// When they don't all fit the car, the first page is a row per run of
/// letters, and each run has its own pages (All letters first, More last);
/// every page turns in place.
fn a_to_z(which: &CarList, mut rows: Vec<((char, String), CarItem)>, noun: (&str, &str), page: usize, room: usize) -> Vec<CarItem> {
    // A to Z, # after Z.
    rows.sort_by(|((a, ka), _), ((b, kb), _)| (*a == '#', a, ka).cmp(&(*b == '#', b, kb)));
    if rows.len() <= room {
        return rows.into_iter().map(|(_, r)| r).collect();
    }
    let letters: Vec<char> = rows.iter().map(|((l, _), _)| *l).collect();
    let runs = letter_runs(&letters, room);
    let turn = |page| CarAction::Turn { list: which.clone(), page, room };
    let count = |n: usize| if n == 1 { format!("1 {}", noun.0) } else { format!("{n} {}", noun.1) };
    // Every page after the first: its run, and its rows.
    let mut pages: Vec<(usize, usize, usize)> = Vec::new();
    let mut firsts = Vec::new();
    for (i, run) in runs.iter().enumerate() {
        firsts.push(pages.len() + 1);
        let starts = page_starts(run.end - run.start, room, 1);
        for (k, s) in starts.iter().enumerate() {
            let e = starts.get(k + 1).copied().unwrap_or(run.end - run.start);
            pages.push((i, run.start + s, run.start + e));
        }
    }
    let Some(&(run, start, end)) = page.checked_sub(1).and_then(|p| pages.get(p)) else {
        return runs
            .iter()
            .zip(firsts)
            .map(|(r, first)| CarItem { title: r.label(), subtitle: Some(count(r.end - r.start)), thumb: None, action: turn(first) })
            .collect();
    };
    let run = &runs[run];
    let more = run.end - end;
    let mut out = vec![CarItem { title: "All letters".to_string(), subtitle: None, thumb: None, action: turn(0) }];
    out.extend(rows.drain(start..end).map(|(_, r)| r));
    if more > 0 {
        let subtitle = format!("{more} more {} in {}", if more == 1 { noun.0 } else { noun.1 }, run.label());
        out.push(CarItem { title: "More".to_string(), subtitle: Some(subtitle), thumb: None, action: turn(page + 1) });
    }
    out
}

/// An artist's list: Popular (which plays on through the albums, as the
/// artist page's play does), then every release, newest first. With no
/// signal, their downloaded songs come first instead: Popular is the
/// server's.
fn artist(c: &Connection, which: &CarList, id: &str, view: &View, page: usize) -> AppResult<Vec<CarItem>> {
    let mut albums = queries::artist_albums(c, id, ROWS_MAX)?;
    sort_newest_first(&mut albums);
    let mut head = Vec::new();
    if let Some(o) = &view.offline {
        let ids = kept_by_artist(c, id, &o.kept)?;
        if !ids.is_empty() {
            let ctx = PlayContext { kind: ContextKind::Tracks, id: None, track_ids: Some(ids.clone()) };
            head.push(CarItem { title: "Downloaded songs".into(), subtitle: Some(songs_count(ids.len())), thumb: None, action: CarAction::Play(ctx) });
        }
    }
    head.push(CarItem { title: "Popular".to_string(), subtitle: None, thumb: None, action: play(ContextKind::Artist, id) });
    // On the artist's own list the name says nothing new: the year and the
    // kind of release do.
    let rows = albums.into_iter().map(artist_album_item).collect();
    Ok(paged(which, view, head, rows, None, page, ("Newer releases", "Older releases")))
}

/// An artist's songs that are on the phone, most played first.
fn kept_by_artist(c: &Connection, id: &str, kept: &Kept) -> AppResult<Vec<String>> {
    let names = serde_json::to_string(&crate::db::merge::names_of(c, id)?).unwrap_or_else(|_| "[]".into());
    let mut st = c.prepare_cached(
        "SELECT id FROM tracks WHERE artist_id IN (SELECT value FROM json_each(?1)) ORDER BY view_count DESC, id",
    )?;
    let ids = st.query_map([names], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
    Ok(ids.into_iter().filter(|t| kept.tracks.contains(t)).collect())
}

fn songs_count(n: usize) -> String {
    if n == 1 { "1 song".to_string() } else { format!("{n} songs") }
}

/// Newest first, as a discography is; demos and unreleased music after
/// everything that came out, then undated releases last in each part.
fn sort_newest_first(albums: &mut [crate::model::Album]) {
    use crate::model::ReleaseSection;
    albums.sort_by_key(|a| {
        let archive = matches!(a.section, ReleaseSection::Demos | ReleaseSection::Unreleased);
        (archive, a.year.is_none(), std::cmp::Reverse(a.year), std::cmp::Reverse(a.added_at))
    });
}

/// The page to show, and for how many rows, when a list laid out for `room`
/// rows is turned to `page` in a car that shows `now`: one that shows fewer
/// since (it started driving) lays the list out again from its start, or
/// the row that goes on would be cut off.
pub fn turned_to(page: usize, room: usize, now: usize) -> (usize, usize) {
    let now = now.clamp(LIST_SHORT, LIST_MAX);
    if now < room { (0, now) } else { (page, room) }
}

/// Where each page of a list's `total` rows starts, for a car that shows
/// `room` rows. The first page has `head` rows of its own first, the others
/// one that goes back, and each page but the last ends in one that goes on.
fn page_starts(total: usize, room: usize, head: usize) -> Vec<usize> {
    let mut starts = vec![0];
    let mut at = 0;
    let mut first = head;
    loop {
        if total - at + first <= room {
            return starts;
        }
        at += room - first - 1;
        first = 1;
        starts.push(at);
    }
}

/// The Downloaded tab, for a car that shows `room` rows: past that, the
/// last row opens them all.
pub fn downloaded(c: &Connection, room: usize) -> AppResult<Vec<CarItem>> {
    let room = room.clamp(LIST_SHORT, LIST_MAX);
    let mut rows = downloads(c)?;
    if rows.len() > room {
        let all = format!("{} in all", rows.len());
        rows.truncate(room - 1);
        rows.push(CarItem { title: "All downloads".into(), subtitle: Some(all), ..open(CarList::Downloaded) });
    }
    Ok(rows)
}

/// Everything kept on the phone, newest first, so the car has music with
/// no signal.
fn downloads(c: &Connection) -> AppResult<Vec<CarItem>> {
    use crate::downloads::store::{self, ItemKind};
    let mut rows = store::items(c)?;
    rows.reverse();
    let albums: Vec<String> = rows.iter().filter(|r| r.key.kind == ItemKind::Album).map(|r| r.key.id.clone()).collect();
    let albums = queries::albums_by_ids(c, &albums)?;
    Ok(rows
        .into_iter()
        .map(|r| match r.key.kind {
            ItemKind::Album => match albums.iter().find(|a| a.id == r.key.id) {
                Some(a) => album_item(a.clone()),
                None => CarItem { action: songs(ContextKind::Album, &r.key.id, &r.title), title: r.title, subtitle: None, thumb: None },
            },
            ItemKind::Playlist => CarItem {
                action: songs(ContextKind::Playlist, &r.key.id, &r.title),
                title: r.title,
                subtitle: Some("Playlist".into()),
                thumb: None,
            },
            ItemKind::Liked => CarItem {
                title: "Liked songs".into(),
                subtitle: None,
                thumb: None,
                action: songs(ContextKind::Liked, "liked", "Liked songs"),
            },
            ItemKind::Mix => CarItem {
                title: r.title,
                subtitle: Some("Mix".into()),
                thumb: None,
                action: CarAction::Play(PlayContext {
                    kind: ContextKind::Tracks,
                    id: None,
                    track_ids: store::item_tracks(c, &r.key).ok(),
                }),
            },
        })
        .collect())
}

/// What's playing, for the Radio tab's first stations.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Playing {
    pub track_id: String,
    pub title: String,
    pub artist_id: String,
    pub artist: String,
}

/// The albums the Radio tab offers, picked once per drive so the rows stay
/// put while you look at them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RadioPicks {
    random: Option<String>,
    forgotten: Option<String>,
}

impl RadioPicks {
    /// Nothing to offer (an empty library, or one not read yet): worth
    /// picking again.
    pub fn is_empty(&self) -> bool {
        self.random.is_none()
    }

    /// Picks them; with no signal, from the albums on the phone.
    pub fn draw(c: &Connection, kept: Option<&Kept>) -> AppResult<Self> {
        let here = |id: &str| kept.is_none_or(|k| k.item(ItemKind::Album, id));
        let pick = |sql: &str| -> AppResult<Option<String>> {
            let mut st = c.prepare(sql)?;
            let mut rows = st.query([])?;
            while let Some(r) = rows.next()? {
                let id: String = r.get(0)?;
                if here(&id) {
                    return Ok(Some(id));
                }
            }
            Ok(None)
        };
        Ok(Self {
            random: pick("SELECT id FROM albums ORDER BY random()")?,
            // Played before, but not in the last 90 days.
            forgotten: pick(
                "SELECT id FROM albums WHERE view_count > 0 AND last_viewed_at < strftime('%s','now') - 90 * 86400
                 ORDER BY random()",
            )?,
        })
    }
}

/// Stations for the artists you play most.
const TOP_STATIONS: usize = 4;

/// The Radio tab: one-tap stations, Platter's own (nothing from outside).
pub fn radio(c: &Connection, playing: Option<&Playing>, picks: &RadioPicks) -> AppResult<Vec<CarItem>> {
    let mut out = Vec::new();
    let station = |a_id: &str, name: &str, thumb: Option<String>| CarItem {
        title: format!("{name} radio"),
        subtitle: None,
        thumb,
        action: play(ContextKind::Radio, &format!("artist:{a_id}")),
    };
    let theirs = playing.filter(|p| !p.artist_id.is_empty() && !p.artist.is_empty());
    if let Some(p) = playing {
        out.push(CarItem {
            title: format!("Radio from {}", p.title),
            subtitle: Some(p.artist.clone()),
            thumb: None,
            action: play(ContextKind::Radio, &format!("track:{}", p.track_id)),
        });
    }
    if let Some(p) = theirs {
        out.push(station(&p.artist_id, &p.artist, None));
    }
    out.extend(
        queries::top_artists(c, TOP_STATIONS + 1)?
            .into_iter()
            .filter(|a| theirs.is_none_or(|p| p.artist_id != a.id) && !crate::lyrics::various_artists(&a.title))
            .take(TOP_STATIONS)
            .map(|a| station(&a.id, &a.title, a.thumb)),
    );
    for (id, title) in [(&picks.random, "A random album"), (&picks.forgotten, "One you haven't played in a while")] {
        let Some(id) = id else { continue };
        out.extend(queries::albums_by_ids(c, std::slice::from_ref(id))?.into_iter().map(|a| CarItem {
            title: title.into(),
            subtitle: Some(format!("{} by {}", a.title, a.artist_title)),
            thumb: a.thumb.clone(),
            action: play(ContextKind::Album, &a.id),
        }));
    }
    Ok(out)
}

fn album_item(a: crate::model::Album) -> CarItem {
    CarItem {
        subtitle: Some(a.artist_title.clone()),
        thumb: a.thumb.clone(),
        action: songs(ContextKind::Album, &a.id, &a.title),
        title: a.title,
    }
}

/// The centred square to crop a `w` x `h` picture to, as (x, y, side) in
/// whole pixels; None when it's square already (or empty).
pub fn square_crop(w: usize, h: usize) -> Option<(usize, usize, usize)> {
    if w == h || w == 0 || h == 0 {
        return None;
    }
    let side = w.min(h);
    Some(((w - side) / 2, (h - side) / 2, side))
}

/// "2011", "EP · 2019", "Single".
pub fn release_line(year: Option<i32>, format: Option<&str>) -> Option<String> {
    let kind = match format {
        Some("ep") => Some("EP"),
        Some("single") => Some("Single"),
        Some("compilation") => Some("Compilation"),
        _ => None,
    };
    match (kind, year) {
        (Some(k), Some(y)) => Some(format!("{k} · {y}")),
        (Some(k), None) => Some(k.to_string()),
        (None, Some(y)) => Some(y.to_string()),
        (None, None) => None,
    }
}

fn artist_album_item(a: crate::model::Album) -> CarItem {
    CarItem {
        subtitle: release_line(a.year, a.format.as_deref()),
        thumb: a.thumb.clone(),
        action: songs(ContextKind::Album, &a.id, &a.title),
        title: a.title,
    }
}

fn playlist_item(p: crate::model::Playlist) -> CarItem {
    CarItem {
        subtitle: Some(songs_count(p.track_count as usize)),
        thumb: p.thumb.clone(),
        action: songs(ContextKind::Playlist, &p.id, &p.title),
        title: p.title,
    }
}

fn artist_item(a: crate::model::Artist) -> CarItem {
    CarItem {
        subtitle: None,
        thumb: a.thumb.clone(),
        action: CarAction::Open(CarList::Artist { id: a.id, name: a.title.clone() }),
        title: a.title,
    }
}

fn home_item(h: HomeItem) -> CarItem {
    match h {
        HomeItem::Album { album } => album_item(album),
        HomeItem::Artist { artist } => artist_item(artist),
        HomeItem::Playlist { playlist } => playlist_item(playlist),
    }
}

/// After a like that didn't go through, whether the heart goes back: not
/// when another song is showing or the heart was tapped again since.
pub fn like_goes_back(shown_track: Option<&str>, shown_liked: bool, track: &str, tried: bool) -> bool {
    shown_track == Some(track) && shown_liked == tried
}

/// An opened album, playlist, mix or Liked songs: Play and Shuffle first,
/// then each song, which plays it from there. An album ends with a way to
/// the rest of the artist's music.
fn songs_list(c: &Connection, which: &CarList, kind: ContextKind, id: &str, view: &View, page: usize) -> AppResult<Vec<CarItem>> {
    let tracks = match kind {
        ContextKind::Album => queries::album_tracks(c, id)?,
        // The list the player plays, so a row's place is the song's place
        // there (and a playlist made here opens by the id it had).
        ContextKind::Playlist => queries::playlist_page(c, id)?.tracks,
        ContextKind::Mix => crate::mixes::store::tracks(c, id)?.0,
        ContextKind::Liked => crate::db::likes::liked_tracks(c, view.liked_min)?,
        ContextKind::Artist | ContextKind::Tracks | ContextKind::Search | ContextKind::Radio => Vec::new(),
    };
    let context = || PlayContext { kind, id: Some(id.to_string()), track_ids: None };
    let head = vec![
        CarItem {
            title: "Play".into(),
            subtitle: Some(songs_count(tracks.len())),
            thumb: None,
            action: CarAction::Start { context: context(), shuffle: false },
        },
        CarItem { title: "Shuffle".into(), subtitle: None, thumb: None, action: CarAction::Start { context: context(), shuffle: true } },
    ];
    let more_by = match kind {
        ContextKind::Album => queries::albums_by_ids(c, &[id.to_string()])?
            .into_iter()
            .next()
            .filter(|a| !a.artist_id.is_empty() && !crate::lyrics::various_artists(&a.artist_title))
            .map(|a| CarItem {
                title: format!("More by {}", a.artist_title),
                subtitle: None,
                thumb: None,
                action: CarAction::Open(CarList::Artist { id: a.artist_id, name: a.artist_title }),
            }),
        _ => None,
    };
    // An album's songs share its cover; other lists show each song's.
    let own_covers = kind != ContextKind::Album;
    let rows = tracks
        .into_iter()
        .enumerate()
        .map(|(index, t)| CarItem {
            subtitle: Some(t.track_artist.clone().unwrap_or_else(|| t.artist_title.clone())),
            thumb: if own_covers { t.thumb.clone() } else { None },
            action: CarAction::PlayFrom { context: context(), track_id: t.id.clone(), index },
            title: t.title,
        })
        .collect();
    Ok(paged(which, view, head, rows, more_by, page, ("Earlier songs", "More songs")))
}

/// Most rows a search shows: what every car has room for.
pub const FOUND_MAX: usize = LIST_SHORT;

/// What the car's search shows for what's typed: the best match, then
/// artists, songs, albums and playlists from the library copy on the phone,
/// so it's quick and works with no signal (for what's kept). Nothing typed
/// yet shows nothing.
pub fn search_rows(db: &crate::db::DbHandle, query: &str, offline: Option<&Offline>) -> AppResult<Vec<CarItem>> {
    use crate::db::types::{SearchFilter, SearchKind};
    let query = query.trim();
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let found = crate::db::search::search(db, query, SearchFilter::All, Some(FOUND_MAX as u32))?;
    let said = |what: &str, by: &str| Some(format!("{what} by {by}"));
    let song = |t: crate::model::Track| CarItem {
        subtitle: said("Song", t.track_artist.as_deref().unwrap_or(&t.artist_title)),
        thumb: t.thumb.clone(),
        action: CarAction::PlaySong { album_id: t.album_id, track_id: t.id },
        title: t.title,
    };
    let album = |a: crate::model::Album| CarItem { subtitle: said("Album", &a.artist_title), ..album_item(a) };
    let artist = |a| CarItem { subtitle: Some("Artist".into()), ..artist_item(a) };
    let playlist = |p| CarItem { subtitle: Some("Playlist".into()), ..playlist_item(p) };
    let top = found.top.and_then(|t| match t.kind {
        SearchKind::Artist => t.artist.map(artist),
        SearchKind::Album => t.album.map(album),
        SearchKind::Playlist => t.playlist.map(playlist),
        _ => t.track.map(song),
    });
    let keep = |rows: Vec<CarItem>, most: usize| -> Vec<CarItem> {
        let rows = match offline {
            Some(o) => offline_rows(rows, &o.kept, o.only),
            None => rows,
        };
        rows.into_iter().take(most).collect()
    };
    let mut out = keep(top.into_iter().collect(), 1);
    let kinds = [
        keep(found.artists.into_iter().map(artist).collect(), 3),
        keep(found.songs.into_iter().map(song).collect(), 5),
        keep(found.albums.into_iter().map(album).collect(), 3),
        keep(found.playlists.into_iter().map(playlist).collect(), 2),
    ];
    for row in kinds.into_iter().flatten() {
        if out.len() < FOUND_MAX && !out.contains(&row) {
            out.push(row);
        }
    }
    if out.is_empty() {
        out.push(match offline {
            Some(_) => info("Nothing on your phone by that name", Some("The rest of your library needs a connection")),
            None => info("Nothing in your library by that name", Some(ASK_SIRI)),
        });
    }
    Ok(out)
}

/// What to do instead of typing.
pub const ASK_SIRI: &str = "Ask Siri to play it on Platter";

/// What the car says when a picked row doesn't play, longest first (the car
/// shows the one that fits).
pub fn wont_play(offline: bool) -> [&'static str; 2] {
    if offline {
        ["That needs a connection. Your downloads still play.", "Needs a connection"]
    } else {
        ["That wouldn't play. Try it again in a moment.", "That wouldn't play"]
    }
}

/// What the car says when Search is picked while it hides the keyboard,
/// longest first.
pub const NO_KEYBOARD: [&str; 2] =
    ["Your car hides the keyboard while you drive. Ask Siri to play something on Platter.", "Ask Siri instead"];

/// What's playing, as far as marking rows goes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NowKey {
    /// The context the queue plays (album, playlist, mix...), with its id.
    pub context: Option<(ContextKind, String)>,
    /// The playing song's album.
    pub album_id: Option<String>,
    /// The playing song.
    pub track_id: Option<String>,
}

/// The playing song's album, opened to its songs: what Now Playing's album
/// button shows. None when nothing plays or the album isn't in the library.
pub fn now_album(c: &Connection, now: &NowKey) -> AppResult<Option<CarList>> {
    let Some(id) = &now.album_id else { return Ok(None) };
    Ok(queries::albums_by_ids(c, std::slice::from_ref(id))?
        .into_iter()
        .next()
        .map(|a| CarList::Songs { kind: ContextKind::Album, id: a.id, title: a.title }))
}

/// Whether a row plays what's playing now, to show it as playing: the same
/// album, playlist, mix or Liked songs, or the album the playing song is on.
pub fn is_playing(item: &CarItem, now: &NowKey) -> bool {
    let (kind, id) = match &item.action {
        // A song in an opened list: that song, in that list.
        CarAction::PlayFrom { context, track_id, .. } => {
            let same_list = match (&context.id, &now.context) {
                (Some(id), Some((k, cid))) => *k == context.kind && cid == id,
                _ => false,
            };
            return same_list && now.track_id.as_deref() == Some(track_id.as_str());
        }
        CarAction::Open(CarList::Songs { kind, id, .. }) => (*kind, id),
        CarAction::Play(ctx) | CarAction::Shuffle(ctx) if ctx.track_ids.is_none() => match &ctx.id {
            Some(id) => (ctx.kind, id),
            None => return false,
        },
        _ => return false,
    };
    if now.context.as_ref().is_some_and(|(k, cid)| *k == kind && cid == id) {
        return true;
    }
    kind == ContextKind::Album && now.album_id.as_deref() == Some(id.as_str())
}

/// Up next on the car: the songs queued by hand, then the rest of what's
/// playing, at most [`LIST_MAX`]. Picking one plays it.
pub fn up_next(q: &QueueView) -> Vec<CarItem> {
    q.user_queue
        .iter()
        .chain(&q.next_up)
        .take(LIST_MAX)
        .map(|i| CarItem {
            title: i.track.title.clone(),
            subtitle: Some(i.track.track_artist.clone().unwrap_or_else(|| i.track.artist_title.clone())),
            thumb: i.track.thumb.clone(),
            action: CarAction::Jump(i.item_id.clone()),
        })
        .collect()
}

/// The car's repeat button steps Off, All, One, and back to Off.
pub fn next_repeat(r: Repeat) -> Repeat {
    match r {
        Repeat::Off => Repeat::All,
        Repeat::All => Repeat::One,
        Repeat::One => Repeat::Off,
    }
}

/// Whether the car can show the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// No account and no other server: nothing to show yet.
    SignedOut,
    /// Signed in, but the server is out of reach: only downloads play.
    Unreachable,
    Online,
}

/// How things stand, from the Plex account's health, what's known about
/// its saved sign-in, and whether another server (Jellyfin, Navidrome) is
/// set up. With another server, a Plex account that isn't signed in doesn't
/// count. Only a sign-in known to be gone says to sign in: one still being
/// read or connected (no signal, the phone locked since it restarted) is
/// out of reach, so downloads play.
pub fn reach(plex: &Health, saved: SavedSignIn, other_servers: bool) -> Reach {
    match plex.status {
        HealthStatus::NoAuth if !plex.cached_only => match saved {
            _ if other_servers => Reach::Online,
            SavedSignIn::None => Reach::SignedOut,
            SavedSignIn::Saved | SavedSignIn::Unknown => Reach::Unreachable,
        },
        _ if plex.cached_only => Reach::Unreachable,
        _ => Reach::Online,
    }
}

/// The car's tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Home,
    Library,
    Downloaded,
    Radio,
}

pub const SIGN_IN: &str = "Open Platter on your phone to sign in";
pub const UNREACHABLE: &str = "Can't reach your server";

fn info(title: &str, subtitle: Option<&str>) -> CarItem {
    CarItem { title: title.to_string(), subtitle: subtitle.map(str::to_string), thumb: None, action: CarAction::Info }
}

/// A tab's rows for how things stand. Signed out, every tab says to sign in
/// on the phone; with the server out of reach, Downloaded still lists what's
/// kept and the others say so. `rows` reads the tab only when it shows.
pub fn tab_rows(tab: Tab, reach: Reach, rows: impl FnOnce() -> Vec<CarItem>) -> Vec<CarItem> {
    match (reach, tab) {
        (Reach::SignedOut, _) => vec![info(SIGN_IN, None)],
        (Reach::Unreachable, Tab::Downloaded) | (Reach::Online, _) => rows(),
        (Reach::Unreachable, _) => vec![info(UNREACHABLE, Some("Downloaded music still plays"))],
    }
}

/// A car that drops and comes back within this many seconds is the same
/// drive (a loose cable, a car that restarts its screen): nothing changes.
pub const RECONNECT_GRACE_S: u64 = 30;

/// How things stand when a car connects.
#[derive(Debug, Clone, PartialEq)]
pub struct Connect {
    /// "Resume when the car connects".
    pub resume_on: bool,
    pub reach: Reach,
    pub status: PlayerStatus,
    /// The song the player would play on: (id, kept on the phone).
    pub track: Option<(String, bool)>,
    /// Seconds since the car last left, if it left during this run (see
    /// [`since_left`]).
    pub since_disconnect_s: Option<u64>,
}

/// Seconds since the car left, from the monotonic clock and the wall clock.
/// Apple's monotonic clock stops while the phone sleeps, so a short drive
/// and a night asleep can read as seconds; the wall clock counts the sleep.
/// The longer of the two wins, and a wall clock that went backwards counts
/// as long ago: a missed resume is worse than a resume after a blink.
pub fn since_left(mono_s: u64, wall_s: Option<u64>) -> u64 {
    wall_s.map_or(u64::MAX, |w| w.max(mono_s))
}

/// What to do when a car connects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnConnect {
    Nothing,
    /// Play on from where the player stopped.
    Resume,
}

/// Plays on where you left off when the car connects, if the setting is
/// on. Never when it's already playing, when nothing was playing, when the
/// car only blinked, or when the song can't play (out of reach and not
/// kept on the phone). Nothing new is started: no queue, no sound.
pub fn on_connect(c: &Connect) -> OnConnect {
    if !c.resume_on || c.since_disconnect_s.is_some_and(|s| s < RECONNECT_GRACE_S) {
        return OnConnect::Nothing;
    }
    if !matches!(c.status, PlayerStatus::Paused | PlayerStatus::Idle) {
        return OnConnect::Nothing;
    }
    match (&c.track, c.reach) {
        (None, _) | (_, Reach::SignedOut) => OnConnect::Nothing,
        (Some((_, kept)), Reach::Unreachable) if !kept => OnConnect::Nothing,
        _ => OnConnect::Resume,
    }
}

/// What's kept on the phone: items with at least one finished song, and
/// every finished song.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Kept {
    pub items: HashSet<(ItemKind, String)>,
    pub tracks: HashSet<String>,
    /// Artists with a finished song.
    pub artists: HashSet<String>,
}

impl Kept {
    pub fn read(c: &Connection) -> AppResult<Self> {
        let items = dl_store::all_item_counts(c)?
            .into_iter()
            .filter(|(_, n)| n.done > 0)
            .filter_map(|((kind, id), _)| Some((ItemKind::parse(&kind).ok()?, id)))
            .collect();
        let tracks = dl_store::done_files(c)?.into_iter().map(|(t, _)| t).collect();
        let mut st = c.prepare_cached(
            "SELECT DISTINCT t.artist_id FROM download_files f JOIN tracks t ON t.id = f.track_id
             WHERE f.state = 'done' AND f.file IS NOT NULL AND t.artist_id IS NOT NULL",
        )?;
        let artists = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        Ok(Self { items, tracks, artists })
    }

    fn item(&self, kind: ItemKind, id: &str) -> bool {
        self.items.contains(&(kind, id.to_string()))
    }

    /// Whether picking this row plays something with no signal. Rows that
    /// don't play (lists, messages, Up next) always count.
    pub fn plays(&self, action: &CarAction) -> bool {
        let (kind, id) = match action {
            CarAction::Play(ctx) | CarAction::Shuffle(ctx) => {
                if let Some(ids) = &ctx.track_ids {
                    return ids.iter().any(|t| self.tracks.contains(t));
                }
                (ctx.kind, ctx.id.as_deref().unwrap_or_default())
            }
            // An album, playlist or mix to open: as playing it would.
            CarAction::Open(CarList::Songs { kind, id, .. }) => (*kind, id.as_str()),
            // A song in an opened list: that song.
            CarAction::PlayFrom { track_id, .. } | CarAction::PlaySong { track_id, .. } => return self.tracks.contains(track_id),
            CarAction::Open(CarList::Artist { id, .. }) => return self.artists.contains(id),
            CarAction::Start { context, .. } => (context.kind, context.id.as_deref().unwrap_or_default()),
            CarAction::ShuffleLibrary => return !self.tracks.is_empty(),
            CarAction::Open(_) | CarAction::Search | CarAction::Turn { .. } | CarAction::Jump(_) | CarAction::Info => return true,
        };
        match kind {
            ContextKind::Album => self.item(ItemKind::Album, id),
            ContextKind::Playlist => self.item(ItemKind::Playlist, id),
            ContextKind::Liked => self.item(ItemKind::Liked, ""),
            ContextKind::Mix => self.item(ItemKind::Mix, id),
            // Popular and radio are drawn from the server.
            ContextKind::Artist | ContextKind::Radio | ContextKind::Tracks | ContextKind::Search => false,
        }
    }
}

/// The subtitle of a row that can't play with no signal.
pub const NEEDS_CONNECTION: &str = "Needs a connection";

/// A list's rows with no signal. With "Show downloads only when offline",
/// rows that can't play go; without it they stay, say so, and do nothing.
pub fn offline_rows(items: Vec<CarItem>, kept: &Kept, only_downloads: bool) -> Vec<CarItem> {
    items
        .into_iter()
        .filter_map(|i| {
            if kept.plays(&i.action) {
                Some(i)
            } else if only_downloads {
                None
            } else {
                Some(CarItem { subtitle: Some(NEEDS_CONNECTION.into()), action: CarAction::Info, ..i })
            }
        })
        .collect()
}

/// Home's sections with no signal, as [`offline_rows`]. A row of covers
/// keeps only covers that play (they have no room to say why not); a
/// section left empty goes.
pub fn offline_sections(sections: Vec<CarSection>, kept: &Kept, only_downloads: bool) -> Vec<CarSection> {
    sections
        .into_iter()
        .filter_map(|s| {
            let rows: Vec<CarRow> = s
                .rows
                .into_iter()
                .filter_map(|r| match r {
                    CarRow::Item(i) => offline_rows(vec![i], kept, only_downloads).pop().map(CarRow::Item),
                    CarRow::Covers { title, items } => {
                        let items: Vec<CarItem> = items.into_iter().filter(|i| kept.plays(&i.action)).collect();
                        (!items.is_empty()).then_some(CarRow::Covers { title, items })
                    }
                })
                .collect();
            (!rows.is_empty()).then_some(CarSection { header: s.header, rows })
        })
        .collect()
}

/// A tab's rows with the server out of reach: what plays, or the message
/// when nothing does.
pub fn offline_tab(items: Vec<CarItem>, kept: &Kept, only_downloads: bool) -> Vec<CarItem> {
    let rows = offline_rows(items, kept, only_downloads);
    if rows.iter().all(|r| r.action == CarAction::Info) {
        return vec![info(UNREACHABLE, Some("Downloaded music still plays"))];
    }
    rows
}

/// "Shuffle my library" with no signal: a random draw of the kept songs.
pub fn shuffle_downloads_context(c: &Connection) -> AppResult<PlayContext> {
    let mut st = c.prepare_cached(
        "SELECT track_id FROM download_files WHERE state = 'done' AND file IS NOT NULL ORDER BY random() LIMIT ?1",
    )?;
    let ids = st.query_map([SHUFFLE_MAX as i64], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
    Ok(PlayContext { kind: ContextKind::Tracks, id: None, track_ids: Some(ids) })
}

/// Rows the car marks explicit (`CPListItem.explicitContent`): explicit
/// songs, albums with an explicit song, and Up next rows playing one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExplicitRows {
    tracks: HashSet<String>,
    albums: HashSet<String>,
    /// Up next rows, by queue item id.
    queue: HashSet<String>,
}

impl ExplicitRows {
    /// Whether a row gets the car's explicit mark.
    pub fn marks(&self, item: &CarItem) -> bool {
        match &item.action {
            CarAction::PlayFrom { track_id, .. } | CarAction::PlaySong { track_id, .. } => self.tracks.contains(track_id),
            CarAction::Jump(item_id) => self.queue.contains(item_id),
            CarAction::Open(CarList::Songs { kind: ContextKind::Album, id, .. }) => self.albums.contains(id),
            CarAction::Play(ctx) | CarAction::Shuffle(ctx) if ctx.kind == ContextKind::Album => {
                ctx.id.as_ref().is_some_and(|id| self.albums.contains(id))
            }
            _ => false,
        }
    }

    /// Adds another list's marks.
    pub fn extend(&mut self, other: ExplicitRows) {
        self.tracks.extend(other.tracks);
        self.albums.extend(other.albums);
        self.queue.extend(other.queue);
    }
}

/// The explicit marks for these rows (and rows of covers in sections).
pub fn explicit_rows<'a>(c: &Connection, items: impl IntoIterator<Item = &'a CarItem>) -> AppResult<ExplicitRows> {
    let mut out = ExplicitRows::default();
    for item in items {
        match &item.action {
            CarAction::PlayFrom { track_id, .. } | CarAction::PlaySong { track_id, .. } => {
                if crate::explicit::track_explicit(c, track_id)? {
                    out.tracks.insert(track_id.clone());
                }
            }
            CarAction::Open(CarList::Songs { kind: ContextKind::Album, id, .. }) => {
                if crate::explicit::album_explicit(c, id)? {
                    out.albums.insert(id.clone());
                }
            }
            CarAction::Play(ctx) | CarAction::Shuffle(ctx) if ctx.kind == ContextKind::Album => {
                if let Some(id) = &ctx.id
                    && crate::explicit::album_explicit(c, id)?
                {
                    out.albums.insert(id.clone());
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// The explicit marks for a tab of sections.
pub fn explicit_sections(c: &Connection, sections: &[CarSection]) -> AppResult<ExplicitRows> {
    let items = sections.iter().flat_map(|s| s.rows.iter()).filter_map(|r| match r {
        CarRow::Item(i) => Some(i),
        CarRow::Covers { .. } => None,
    });
    explicit_rows(c, items)
}

/// The explicit marks for Up next ([`up_next`]).
pub fn explicit_queue(c: &Connection, q: &QueueView) -> AppResult<ExplicitRows> {
    let mut out = ExplicitRows::default();
    for i in q.user_queue.iter().chain(&q.next_up).take(LIST_MAX) {
        if crate::explicit::track_explicit(c, &i.track.id)? {
            out.queue.insert(i.item_id.clone());
        }
    }
    Ok(out)
}

pub mod siri;

#[cfg(target_os = "ios")]
pub mod ios;
#[cfg(target_os = "ios")]
pub mod siri_ios;
#[cfg(target_os = "ios")]
mod siri_tell;

#[cfg(test)]
mod tests;
