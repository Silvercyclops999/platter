//! "Hey Siri, play … on Platter": what Siri understood, matched against the
//! library copy on the phone, so it works with no signal for what's there.
//! The iOS side (the intent handling) hands the request to [`resolve`] and
//! plays what comes back; likes and "add this to my playlist" find their
//! song and playlist with [`song_for`] and [`playlist_named`].

use std::collections::HashSet;

use rusqlite::Connection;

use super::{CarAction, Kept};
use crate::audio::queue::Repeat;
use crate::audio::source::{ContextKind, PlayContext};
use crate::db::DbHandle;
use crate::db::queries;
use crate::db::searchtext;
use crate::db::types::SearchFilter;
use crate::error::AppResult;

/// What Siri says the request is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SiriKind {
    Song,
    Album,
    Artist,
    Playlist,
    Genre,
    /// A station or radio ("play Kanye West radio").
    Station,
    /// Siri didn't say ("play Watch the Throne on Platter").
    #[default]
    Unknown,
}

impl SiriKind {
    /// From Intents' `INMediaItemType`: song 1, album 2, artist 3, genre 4,
    /// playlist 5, and the stations (music 9, radio 16, station 17,
    /// algorithmic 19); anything else ("music") is left to the search.
    pub fn from_media_type(t: isize) -> Self {
        match t {
            1 => SiriKind::Song,
            2 => SiriKind::Album,
            3 => SiriKind::Artist,
            4 => SiriKind::Genre,
            5 => SiriKind::Playlist,
            9 | 16 | 17 | 19 => SiriKind::Station,
            _ => SiriKind::Unknown,
        }
    }
}

/// Where in the queue it goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SiriQueue {
    /// Play it now.
    #[default]
    Now,
    /// "Play this next".
    Next,
    /// "Add this to the queue".
    Later,
}

impl SiriQueue {
    /// From `INPlaybackQueueLocation`: next 2, later 3; now and unknown play now.
    pub fn from_location(t: isize) -> Self {
        match t {
            2 => SiriQueue::Next,
            3 => SiriQueue::Later,
            _ => SiriQueue::Now,
        }
    }
}

/// Which of several Siri wants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SiriSort {
    #[default]
    Any,
    /// "The new Drake album".
    Newest,
    /// "Kanye's popular songs", "trending".
    Popular,
}

impl SiriSort {
    /// From `INMediaSortOrder`: newest 1, popular 5, trending 7.
    pub fn from_order(t: isize) -> Self {
        match t {
            1 => SiriSort::Newest,
            5 | 7 => SiriSort::Popular,
            _ => SiriSort::Any,
        }
    }
}

/// From `INPlaybackRepeatMode`: none 1, all 2, one 3; unknown leaves repeat
/// as it is.
pub fn repeat_from(t: isize) -> Option<Repeat> {
    match t {
        1 => Some(Repeat::Off),
        2 => Some(Repeat::All),
        3 => Some(Repeat::One),
        _ => None,
    }
}

/// A request as Siri understood it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SiriAsk {
    /// The item's name ("Watch the Throne", "Liked Songs"); None for "play
    /// some music on Platter".
    pub name: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub kind: SiriKind,
    pub shuffle: bool,
    pub repeat: Option<Repeat>,
    pub queue: SiriQueue,
    /// "Resume", "play Platter": carry on with what was playing.
    pub resume: bool,
    pub genres: Vec<String>,
    pub moods: Vec<String>,
    pub sort: SiriSort,
    /// About the playing song ("play more like this", "I like this song").
    pub this: bool,
    /// When it came out, first and last year ("play 90s music").
    pub years: Option<(i32, i32)>,
    /// Something Platter told Siri about earlier (a suggestion on the lock
    /// screen): its own key, see [`key_of`].
    pub key: Option<String>,
}

impl SiriAsk {
    fn name(&self) -> Option<&str> {
        self.name.as_deref().map(str::trim).filter(|n| !n.is_empty())
    }

    fn artist(&self) -> Option<&str> {
        self.artist.as_deref().map(str::trim).filter(|n| !n.is_empty())
    }
}

/// What to play for it.
#[derive(Debug, Clone, PartialEq)]
pub struct SiriPlay {
    pub context: PlayContext,
    /// Start here (a song asked for by name, played within its album).
    pub start_track_id: Option<String>,
    pub shuffle: bool,
    /// Repeat to set, when Siri heard one.
    pub repeat: Option<Repeat>,
    /// Now, next, or at the end of the queue.
    pub queue: SiriQueue,
    /// What it is, for Siri to say back.
    pub title: String,
}

/// The answer to a play request.
#[derive(Debug, Clone, PartialEq)]
pub enum SiriAnswer {
    Play(SiriPlay),
    /// Carry on with what's in the player.
    Resume,
}

/// The song playing now.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Playing {
    pub track_id: String,
    pub title: String,
}

/// What the request is heard against besides the library.
#[derive(Debug, Clone, Default)]
pub struct Situation {
    pub playing: Option<Playing>,
    /// Something is paused or stopped in the player and can carry on.
    pub can_resume: bool,
    /// No signal: only what's on the phone plays.
    pub offline: Option<Kept>,
}

/// How well a name in the library has to fit the name Siri heard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Match {
    /// It's that name, however it's spelled.
    Sure,
    /// It's close, or it's at least the artist asked for. Tried after music
    /// you don't have, so a song that isn't here is got instead of another
    /// one with a word in common played.
    Close,
}

fn words(s: &str) -> String {
    s.trim().to_lowercase().replace(['\u{2019}', '\''], "")
}

fn is_liked(name: &str) -> bool {
    matches!(
        words(name).as_str(),
        "liked songs" | "my liked songs" | "liked" | "likes" | "my likes" | "favorites" | "favourites" | "my favorites"
            | "my favourites" | "loved songs" | "favorite songs" | "favourite songs" | "my favorite songs"
            | "my favourite songs" | "songs i like" | "songs i liked" | "the songs i like"
    )
}

fn is_everything(name: &str) -> bool {
    matches!(
        words(name).as_str(),
        "my library" | "library" | "my music" | "music" | "everything" | "all my music" | "all songs" | "my songs"
    )
}

/// The names a library goes by that aren't playlists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shelf {
    /// Everything on the phone, shuffled.
    Downloads,
    /// The newest albums, newest first.
    New,
    /// The songs played most.
    Most,
}

fn shelf(name: &str) -> Option<Shelf> {
    let n = words(name);
    let n = n.strip_prefix("my ").unwrap_or(&n);
    match n {
        "downloads" | "downloaded songs" | "downloaded music" | "download" | "downloaded" | "offline music" => Some(Shelf::Downloads),
        "recently added" | "recently added music" | "recently added songs" | "recently added albums" | "newest music" => Some(Shelf::New),
        "top songs" | "most played songs" | "most played" | "most played music" | "top tracks" => Some(Shelf::Most),
        _ => None,
    }
}

fn context(kind: ContextKind, id: &str) -> PlayContext {
    PlayContext { kind, id: Some(id.to_string()), track_ids: None }
}

fn play(context: PlayContext, title: impl Into<String>) -> SiriPlay {
    SiriPlay { context, start_track_id: None, shuffle: false, repeat: None, queue: SiriQueue::Now, title: title.into() }
}

/// Matches the request against the library, as closely as `how` asks; None
/// when nothing fits (or, with no signal, nothing that fits is on the
/// phone). `shuffle_all` makes the "shuffle everything" context (a random
/// draw, as CarPlay's Shuffle my library does; with no signal, of the
/// downloaded songs).
pub fn resolve(
    db: &DbHandle,
    ask: &SiriAsk,
    at: &Situation,
    how: Match,
    shuffle_all: impl FnOnce() -> AppResult<PlayContext>,
) -> AppResult<Option<SiriAnswer>> {
    let mut found = None;
    for a in readings(ask) {
        found = match (pick(db, &a, at, how)?, &at.offline) {
            // Not on the phone: another reading may be.
            (Some(Pick::Play(p)), Some(kept)) => on_phone(db, p, kept)?.map(Pick::Play),
            (f, _) => f,
        };
        if found.is_some() {
            break;
        }
    }
    let offline = at.offline.as_ref();
    let picked = match found {
        Some(Pick::Resume) => return Ok(Some(SiriAnswer::Resume)),
        Some(Pick::Everything) => {
            let mut p = play(shuffle_all()?, "your library");
            p.shuffle = true;
            Some(p).filter(|p| offline.is_none_or(|k| k.plays(&CarAction::Play(p.context.clone()))))
        }
        Some(Pick::Play(p)) => Some(p),
        None => None,
    };
    let Some(mut p) = picked else { return Ok(None) };
    if !p.shuffle {
        p.shuffle = ask.shuffle;
    }
    // "Play Runaway on repeat": that song over and over.
    p.repeat = match (ask.repeat, &p.start_track_id) {
        (Some(Repeat::All), Some(_)) if ask.kind == SiriKind::Song => Some(Repeat::One),
        (r, _) => r,
    };
    // "Play this next" with nothing in the player: play it.
    p.queue = if at.playing.is_none() && !at.can_resume { SiriQueue::Now } else { ask.queue };
    Ok(Some(SiriAnswer::Play(p)))
}

/// What of `p` plays with no signal: all of it when it's kept, or the songs
/// of theirs, or of the playlist, that are; None when nothing is.
fn on_phone(db: &DbHandle, p: SiriPlay, kept: &Kept) -> AppResult<Option<SiriPlay>> {
    let here = match &p.start_track_id {
        Some(t) => kept.tracks.contains(t),
        None => kept.plays(&CarAction::Play(p.context.clone())),
    };
    if here {
        return Ok(Some(p));
    }
    if p.start_track_id.is_some() {
        return Ok(None);
    }
    Ok(kept_part(db, &p.context, kept)?.map(|ids| SiriPlay { context: tracks(ids), ..p }))
}

enum Pick {
    Play(SiriPlay),
    Everything,
    Resume,
}

/// The request as heard, then the other ways to read it: Siri often leaves
/// "Donda by Kanye West" or "Road Trip playlist" whole in the name when it
/// doesn't know the music.
fn readings(ask: &SiriAsk) -> Vec<SiriAsk> {
    let mut first = ask.clone();
    // "The album X" with only an album named.
    if first.name().is_none() && first.album.as_deref().is_some_and(|a| !a.trim().is_empty()) {
        first.name = first.album.take();
        first.kind = SiriKind::Album;
    }
    let mut out = vec![first.clone()];
    let Some(name) = first.name().map(str::to_string) else { return out };
    if first.this {
        return out;
    }
    let low = name.to_lowercase();
    // Cut by the lowercase form's length only when it lines up with the name.
    let same_length = low.len() == name.len();
    let after = |p: &str| (same_length && low.starts_with(p)).then(|| name.get(p.len()..)).flatten().map(str::trim).filter(|s| !s.is_empty());
    let before = |p: &str| {
        (same_length && low.ends_with(p)).then(|| name.get(..name.len() - p.len())).flatten().map(str::trim).filter(|s| !s.is_empty())
    };
    let read = |name: Option<&str>, artist: Option<&str>, kind: SiriKind| SiriAsk {
        name: name.map(str::to_string),
        artist: artist.map(str::to_string).or_else(|| first.artist.clone()),
        kind,
        ..first.clone()
    };
    for p in ["songs by ", "music by ", "something by ", "anything by ", "some music by "] {
        if let Some(a) = after(p) {
            out.push(read(None, Some(a), SiriKind::Unknown));
        }
    }
    for (p, kind) in [("the album ", SiriKind::Album), ("album ", SiriKind::Album), ("the song ", SiriKind::Song), ("song ", SiriKind::Song)] {
        if let Some(n) = after(p) {
            out.push(read(Some(n), None, kind));
        }
    }
    for (p, kind) in [
        (" playlist", SiriKind::Playlist),
        (" mix", SiriKind::Playlist),
        (" radio", SiriKind::Station),
        (" station", SiriKind::Station),
        // "Kanye West songs", then "jazz music".
        (" songs", SiriKind::Unknown),
        (" music", SiriKind::Unknown),
        (" songs", SiriKind::Genre),
        (" music", SiriKind::Genre),
    ] {
        if let Some(n) = before(p) {
            out.push(read(Some(n), None, kind));
        }
    }
    if first.artist().is_none()
        && same_length
        && let Some(at) = low.rfind(" by ")
        && let (Some(n), Some(a)) = (name.get(..at), name.get(at + 4..))
        && !n.trim().is_empty()
        && !a.trim().is_empty()
    {
        out.push(read(Some(n), Some(a), first.kind));
    }
    out
}

fn pick(db: &DbHandle, ask: &SiriAsk, at: &Situation, how: Match) -> AppResult<Option<Pick>> {
    // Something Platter told Siri about: that very thing.
    if let Some(p) = ask.key.as_deref().map(|k| by_key(db, k)).transpose()?.flatten() {
        return Ok(Some(Pick::Play(p)));
    }
    let name = ask.name();
    let tags: Vec<&str> = ask.genres.iter().chain(&ask.moods).map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    // "Play more like this": radio from the playing song.
    if (ask.this || (ask.kind == SiriKind::Station && name.is_none() && ask.artist().is_none()))
        && let Some(p) = &at.playing
    {
        let ctx = context(ContextKind::Radio, &format!("track:{}", p.track_id));
        return Ok(Some(Pick::Play(play(ctx, format!("music like {}", p.title)))));
    }
    // "Play Kanye West radio", "play music like Kanye West".
    if ask.kind == SiriKind::Station
        && let Some(a) = find_artist(db, name.or(ask.artist()).unwrap_or_default(), how)?
    {
        let ctx = context(ContextKind::Radio, &format!("artist:{}", a.id));
        return Ok(Some(Pick::Play(play(ctx, format!("music like {}", a.title)))));
    }
    if ask.kind == SiriKind::Genre {
        let mut all = tags.clone();
        all.extend(name);
        if let Some(p) = by_tags(db, &all, ask.years, at)? {
            return Ok(Some(Pick::Play(p)));
        }
        // No music tagged with it: a playlist or album by that name.
    }
    let Some(name) = name else {
        if let Some(artist) = ask.artist() {
            // "Play Kanye's music from 2010".
            if let Some(years) = ask.years
                && let Some(a) = find_artist(db, artist, how)?
                && let Some(p) = drawn(db, &HashSet::new(), Some(years), Some(&a.id), at, &format!("{} from {}", a.title, years_said(years)))?
            {
                return Ok(Some(Pick::Play(p)));
            }
            // "Play the new Drake album", "play something by X".
            return Ok(by_artist(db, artist, ask.sort, how)?.map(Pick::Play));
        }
        if !tags.is_empty() || ask.years.is_some() {
            // "Play hip-hop", "play something chill", "play 90s music".
            return Ok(by_tags(db, &tags, ask.years, at)?.map(Pick::Play));
        }
        // "Play Platter", "play something": carry on, else the first mix,
        // else everything shuffled.
        if at.can_resume && !ask.shuffle {
            return Ok(Some(Pick::Resume));
        }
        if !ask.shuffle
            && at.offline.is_none()
            && let Some(m) = mixes(db)?.into_iter().next()
        {
            return Ok(Some(Pick::Play(play(context(ContextKind::Mix, &m.id), m.title))));
        }
        return Ok(Some(Pick::Everything));
    };
    if is_liked(name) {
        return Ok(Some(Pick::Play(play(context(ContextKind::Liked, "liked"), "your liked songs"))));
    }
    // A song may be called "Music" or "Downloads"; a library isn't one.
    if ask.kind != SiriKind::Song {
        if is_everything(name) {
            return Ok(Some(Pick::Everything));
        }
        if let Some(s) = shelf(name)
            && let Some(p) = db.read(|c| shelf_songs(c, s))?
        {
            return Ok(Some(Pick::Play(p)));
        }
    }
    // A mix by its name ("play Daily Mix 2", "play my daylist").
    let may_be_mix = matches!(ask.kind, SiriKind::Playlist | SiriKind::Unknown);
    if may_be_mix {
        let n = words(name);
        let n = n.strip_prefix("my ").unwrap_or(&n);
        if let Some(m) = mixes(db)?.into_iter().find(|m| words(&m.title) == n) {
            return Ok(Some(Pick::Play(play(context(ContextKind::Mix, &m.id), m.title))));
        }
    }
    // "Play Kanye's newest album": Siri may hear the artist as the name.
    if ask.sort == SiriSort::Newest
        && matches!(ask.kind, SiriKind::Album | SiriKind::Artist | SiriKind::Unknown)
        && let Some(p) = by_artist(db, ask.artist().unwrap_or(name), SiriSort::Newest, how)?
    {
        return Ok(Some(Pick::Play(p)));
    }
    if let Some(p) = named(db, ask, name, at, how)? {
        return Ok(Some(Pick::Play(p)));
    }
    if how == Match::Sure {
        return Ok(None);
    }
    // "My discover mix from this week" for the mix called Discover.
    if ask.kind == SiriKind::Playlist
        && let Some(m) = mixes(db)?.into_iter().find(|m| !telling(&m.title).is_empty() && has_all_words(name, &m.title))
    {
        return Ok(Some(Pick::Play(play(context(ContextKind::Mix, &m.id), m.title))));
    }
    // Nothing by that name, but the artist is known: play the artist.
    match ask.artist() {
        Some(a) => Ok(by_artist(db, a, SiriSort::Any, how)?.map(Pick::Play)),
        None => Ok(None),
    }
}

/// Candidates looked through for the one that is the name asked for.
const CANDIDATES: u32 = 20;

/// The song, album, artist or playlist called `name`.
fn named(db: &DbHandle, ask: &SiriAsk, name: &str, at: &Situation, how: Match) -> AppResult<Option<SiriPlay>> {
    use crate::db::types::SearchKind;
    let filter = match ask.kind {
        SiriKind::Song => SearchFilter::Songs,
        SiriKind::Album => SearchFilter::Albums,
        SiriKind::Artist => SearchFilter::Artists,
        SiriKind::Playlist => SearchFilter::Playlists,
        _ => SearchFilter::All,
    };
    let bare_name = without_guests(name);
    // The name plus the artist when Siri heard one, then the name alone (a
    // guest on the song isn't in every search).
    let mut queries = Vec::new();
    if let Some(a) = ask.artist() {
        queries.push(format!("{bare_name} {a}"));
    }
    queries.push(bare_name.clone());
    let their = |names: &[&str]| ask.artist().is_none_or(|a| names.iter().any(|n| is_artist(n, a)));
    for (i, query) in queries.iter().enumerate() {
        let found = crate::db::search::search(db, query, filter, Some(CANDIDATES))?;
        let sure = |title: &str| is_called(title, &bare_name) || is_called(title, name);
        let on_album = |t: &crate::model::Track| {
            ask.album.as_deref().filter(|a| !a.trim().is_empty()).is_none_or(|a| is_called(&t.album_title, a) || has_all_words(&t.album_title, a))
        };
        let song_fits = |t: &&crate::model::Track| {
            sure(&t.title) && their(&[&t.artist_title, t.track_artist.as_deref().unwrap_or_default()])
        };
        // With no signal, the copy that's on the phone.
        let here = |t: &crate::model::Track| at.offline.as_ref().is_none_or(|k| k.tracks.contains(&t.id));
        let kept_album = |a: &crate::model::Album| {
            at.offline.as_ref().is_none_or(|k| k.plays(&CarAction::Play(context(ContextKind::Album, &a.id))))
        };
        // The song on the album asked for, else the song.
        // The very name first: "Led Zeppelin" isn't "Led Zeppelin II",
        // however much more that one is played.
        let very = |title: &str| [&bare_name, name].iter().any(|n| is_named(title, n));
        let find_song = || {
            let all: Vec<_> = found.songs.iter().filter(song_fits).collect();
            let fits: Vec<_> = all.iter().filter(|t| very(&t.title)).chain(all.iter().filter(|t| !very(&t.title))).copied().collect();
            let best = |ok: &dyn Fn(&crate::model::Track) -> bool| fits.iter().find(|t| ok(t)).copied();
            best(&|t| here(t) && on_album(t)).or_else(|| best(&here)).or_else(|| best(&on_album)).or_else(|| best(&|_| true)).map(song)
        };
        let find_album = || {
            let fits = || found.albums.iter().filter(|a| sure(&a.title) && their(&[&a.artist_title]));
            fits()
                .find(|a| very(&a.title) && kept_album(a))
                .or_else(|| fits().find(|a| very(&a.title)))
                .or_else(|| fits().find(|a| kept_album(a)))
                .or_else(|| fits().next())
                .map(album)
        };
        // "Halo by Beyonce" is neither a band nor a playlist called Halo.
        let find_artist = || found.artists.iter().find(|a| sure(&a.title) && their(&[&a.title])).map(artist);
        let find_playlist = || {
            if ask.artist().is_some() && ask.kind != SiriKind::Playlist {
                return None;
            }
            let n = words(&bare_name);
            let n = n.strip_prefix("my ").unwrap_or(&n);
            found.playlists.iter().find(|p| sure(&p.title) || is_called(&p.title, n)).map(playlist)
        };
        let top = |sure_only: bool| {
            let top = found.top.as_ref()?;
            let ok = |t: &str| if sure_only { sure(t) } else { shares_a_word(t, name) };
            match top.kind {
                SearchKind::Album => top.album.as_ref().filter(|a| ok(&a.title) && (!sure_only || their(&[&a.artist_title]))).map(album),
                SearchKind::Artist => top.artist.as_ref().filter(|a| ok(&a.title) && (!sure_only || their(&[&a.title]))).map(artist),
                SearchKind::Playlist => top.playlist.as_ref().filter(|p| ok(&p.title) && (!sure_only || ask.artist().is_none())).map(playlist),
                _ => top
                    .track
                    .as_ref()
                    .filter(|t| ok(&t.title) && (!sure_only || (song_fits(t) && here(t))))
                    .map(song),
            }
        };
        let fits = match ask.kind {
            SiriKind::Song => find_song(),
            SiriKind::Album => find_album(),
            SiriKind::Artist => find_artist(),
            SiriKind::Playlist => find_playlist(),
            _ => top(true).or_else(find_artist).or_else(find_playlist).or_else(find_album).or_else(find_song),
        };
        if fits.is_some() {
            return Ok(fits);
        }
        if how == Match::Sure || i > 0 {
            continue;
        }
        // Close enough. A match found only through the artist's name isn't
        // the thing asked for: it has to share a word with the name.
        let near = match ask.kind {
            SiriKind::Song => found.songs.first().filter(|t| shares_a_word(&t.title, name)).map(song),
            SiriKind::Album => found.albums.first().filter(|a| shares_a_word(&a.title, name)).map(album),
            SiriKind::Artist => found.artists.first().filter(|a| shares_a_word(&a.title, name) || searchtext::sounds_like(name, &a.title)).map(artist),
            SiriKind::Playlist => found.playlists.first().filter(|p| shares_a_word(&p.title, name)).map(playlist),
            _ => top(false),
        };
        if near.is_some() {
            return Ok(near);
        }
    }
    Ok(None)
}

fn find_artist(db: &DbHandle, name: &str, how: Match) -> AppResult<Option<crate::model::Artist>> {
    if name.trim().is_empty() {
        return Ok(None);
    }
    let mut found = crate::db::search::search(db, name, SearchFilter::Artists, Some(CANDIDATES))?.artists;
    if let Some(i) = found.iter().position(|a| searchtext::spelled_like(name, &a.title)) {
        return Ok(Some(found.swap_remove(i)));
    }
    if how == Match::Sure {
        return Ok(found.into_iter().find(|a| is_artist(&a.title, name)));
    }
    Ok(found.into_iter().next().filter(|a| shares_a_word(&a.title, name) || searchtext::sounds_like(name, &a.title)))
}

/// The artist, or with [`SiriSort::Newest`] their newest album.
fn by_artist(db: &DbHandle, artist_name: &str, sort: SiriSort, how: Match) -> AppResult<Option<SiriPlay>> {
    let Some(a) = find_artist(db, artist_name, how)? else { return Ok(None) };
    if sort == SiriSort::Newest
        && let Some(newest) = db.read(|c| queries::artist_albums(c, &a.id, 1))?.into_iter().next()
    {
        return Ok(Some(album(&newest)));
    }
    Ok(Some(artist(&a)))
}

fn tracks(ids: Vec<String>) -> PlayContext {
    PlayContext { kind: ContextKind::Tracks, id: None, track_ids: Some(ids) }
}

/// Albums "recently added" plays through.
const NEW_ALBUMS: usize = 20;
/// Songs "my top songs" plays.
const MOST_SONGS: usize = 100;

/// The songs of a [`Shelf`]; None when it's empty.
fn shelf_songs(c: &Connection, s: Shelf) -> AppResult<Option<SiriPlay>> {
    let (ctx, title, shuffle) = match s {
        Shelf::Downloads => (super::shuffle_downloads_context(c)?, "your downloads", true),
        Shelf::New => {
            let mut ids = Vec::new();
            for a in queries::recently_added(c, NEW_ALBUMS)? {
                ids.extend(queries::album_tracks(c, &a.id)?.into_iter().map(|t| t.id));
            }
            (tracks(ids), "what you added lately", false)
        }
        Shelf::Most => {
            let mut st = c.prepare_cached("SELECT id FROM tracks WHERE view_count > 0 ORDER BY view_count DESC, last_viewed_at DESC LIMIT ?1")?;
            let ids = st.query_map([MOST_SONGS as i64], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
            (tracks(ids), "your most played songs", false)
        }
    };
    if ctx.track_ids.as_ref().is_none_or(Vec::is_empty) {
        return Ok(None);
    }
    Ok(Some(SiriPlay { shuffle, ..play(ctx, title) }))
}

/// With no signal, the songs of something that are kept on the phone, in
/// its order; None when none are.
fn kept_part(db: &DbHandle, ctx: &PlayContext, kept: &Kept) -> AppResult<Option<Vec<String>>> {
    let Some(id) = ctx.id.as_deref() else { return Ok(None) };
    let liked_min = crate::settings::load(db).liked_min_rating();
    let ids: Vec<String> = db.read(|c| {
        let all = |v: Vec<crate::model::Track>| v.into_iter().map(|t| t.id).collect();
        Ok(match ctx.kind {
            ContextKind::Album => all(queries::album_tracks(c, id)?),
            ContextKind::Playlist => all(queries::playlist_page(c, id)?.tracks),
            ContextKind::Mix => all(crate::mixes::store::tracks(c, id)?.0),
            ContextKind::Liked => all(crate::db::likes::liked_tracks(c, liked_min)?),
            ContextKind::Artist => super::kept_by_artist(c, id, kept)?,
            ContextKind::Tracks | ContextKind::Search | ContextKind::Radio => Vec::new(),
        })
    })?;
    let here: Vec<String> = ids.into_iter().filter(|t| kept.tracks.contains(t)).collect();
    Ok((!here.is_empty()).then_some(here))
}

/// What Platter calls something it tells Siri about: "album:20",
/// "song:30". None for what has no name of its own (a drawn list).
pub fn key_of(ctx: &PlayContext, start_track_id: Option<&str>) -> Option<String> {
    if let Some(t) = start_track_id {
        return Some(format!("song:{t}"));
    }
    let kind = match ctx.kind {
        ContextKind::Album => "album",
        ContextKind::Artist => "artist",
        ContextKind::Playlist => "playlist",
        ContextKind::Mix => "mix",
        ContextKind::Liked => "liked",
        ContextKind::Radio => "radio",
        ContextKind::Tracks | ContextKind::Search => return None,
    };
    Some(format!("{kind}:{}", ctx.id.as_deref()?))
}

/// What a [`key_of`] key plays; None when it isn't in the library any more.
fn by_key(db: &DbHandle, key: &str) -> AppResult<Option<SiriPlay>> {
    let Some((kind, id)) = key.split_once(':') else { return Ok(None) };
    if kind == "song" {
        let id = [id.to_string()];
        return Ok(db.read(|c| queries::tracks_by_ids(c, &id))?.first().map(song));
    }
    let kind = match kind {
        "album" => ContextKind::Album,
        "artist" => ContextKind::Artist,
        "playlist" => ContextKind::Playlist,
        "mix" => ContextKind::Mix,
        "liked" => ContextKind::Liked,
        "radio" => ContextKind::Radio,
        _ => return Ok(None),
    };
    let ctx = context(kind, id);
    Ok(db.read(|c| title_of(c, &ctx))?.map(|title| play(ctx, title)))
}

/// What something that plays is called, for Siri; None when it's gone or
/// has no name.
pub fn title_of(c: &Connection, ctx: &PlayContext) -> AppResult<Option<String>> {
    use rusqlite::OptionalExtension;
    let Some(id) = ctx.id.as_deref() else { return Ok(None) };
    let one = |sql: &str, id: &str| -> AppResult<Option<String>> { Ok(c.query_row(sql, [id], |r| r.get(0)).optional()?) };
    Ok(match ctx.kind {
        ContextKind::Album => one("SELECT title || ' by ' || artist_title FROM albums WHERE id = ?1", id)?,
        ContextKind::Artist => one("SELECT title FROM artists WHERE id = ?1", id)?,
        ContextKind::Playlist => one("SELECT title FROM playlists WHERE id = ?1", id)?,
        ContextKind::Mix => one("SELECT title FROM mixes WHERE id = ?1", id)?,
        ContextKind::Liked => Some("your liked songs".to_string()),
        ContextKind::Radio => match id.split_once(':') {
            Some(("artist", a)) => one("SELECT title FROM artists WHERE id = ?1", a)?.map(|t| format!("music like {t}")),
            Some(("track", t)) => one("SELECT title FROM tracks WHERE id = ?1", t)?.map(|t| format!("music like {t}")),
            _ => None,
        },
        ContextKind::Tracks | ContextKind::Search => None,
    })
}

/// Names told to Siri ahead of time, most used first.
const VOCABULARY_MAX: usize = 300;

/// The names Siri should know: the playlists and mixes, and the artists,
/// each most used first (Siri may only take in the start of a long list).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Vocabulary {
    pub playlists: Vec<String>,
    pub artists: Vec<String>,
}

pub fn vocabulary(c: &Connection) -> AppResult<Vocabulary> {
    let mut playlists: Vec<String> = queries::home_playlists(c, VOCABULARY_MAX)?.into_iter().map(|p| p.title).collect();
    let mut st = c.prepare_cached("SELECT title FROM mixes ORDER BY position")?;
    playlists.extend(st.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?);
    let mut st = c.prepare_cached("SELECT title FROM artists ORDER BY view_count DESC, sort_title COLLATE NOCASE LIMIT ?1")?;
    let artists = st.query_map([VOCABULARY_MAX as i64], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
    let tidy = |names: Vec<String>| {
        let mut seen = HashSet::new();
        names.into_iter().map(|n| n.trim().to_string()).filter(|n| !n.is_empty() && seen.insert(n.to_lowercase())).take(VOCABULARY_MAX).collect()
    };
    Ok(Vocabulary { playlists: tidy(playlists), artists: tidy(artists) })
}

/// A stored mix, as Siri matches it.
#[derive(Debug, Clone, PartialEq)]
struct SiriMix {
    id: String,
    title: String,
    tag: Option<String>,
}

/// The stored mixes, in their shelf order.
fn mixes(db: &DbHandle) -> AppResult<Vec<SiriMix>> {
    db.read(|c: &Connection| {
        let mut st = c.prepare_cached("SELECT id, title, tag FROM mixes ORDER BY position")?;
        let rows = st.query_map([], |r| Ok(SiriMix { id: r.get(0)?, title: r.get(1)?, tag: r.get(2)? }))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    })
}

/// The forms a genre or mood is matched by: letters and digits only, so
/// "Hip-Hop", "hip hop" and "hiphop" are one, and each part of a compound
/// name ("Hip-Hop/Rap", "R&B/Soul").
fn tag_forms(tag: &str) -> impl Iterator<Item = String> + '_ {
    tag.split(['/', ',', ';']).map(bare).filter(|t| !t.is_empty())
}

/// "1990s", "90s", "80's": a decade heard as a genre.
fn decade(tag: &str) -> Option<(i32, i32)> {
    let t = bare(tag);
    let digits = t.strip_suffix("smusic").or_else(|| t.strip_suffix('s'))?;
    let start: i32 = match digits.len() {
        4 => digits.parse().ok()?,
        2 => {
            let d: i32 = digits.parse().ok()?;
            if d < 30 { 2000 + d } else { 1900 + d }
        }
        _ => return None,
    };
    (start % 10 == 0 && (1900..2100).contains(&start)).then_some((start, start + 9))
}

/// The years of a date range as Siri gives it, from its start and end
/// years. One it left out comes as a number no year has. A decade may end
/// where the next one starts.
pub fn years_from(start: isize, end: isize) -> Option<(i32, i32)> {
    let year = |y: isize| i32::try_from(y).ok().filter(|y| (1000..3000).contains(y));
    let (from, to) = match (year(start), year(end)) {
        (Some(a), Some(b)) => (a.min(b), a.max(b)),
        (Some(y), None) | (None, Some(y)) => (y, y),
        (None, None) => return None,
    };
    Some(if from % 10 == 0 && to == from + 10 { (from, to - 1) } else { (from, to) })
}

fn years_said((from, to): (i32, i32)) -> String {
    if from == to {
        from.to_string()
    } else if from % 10 == 0 && to == from + 9 {
        format!("the {from}s")
    } else {
        format!("{from} to {to}")
    }
}

/// Music for genres, moods and years: the mix made for one of the tags
/// (when no years are asked for and there's a signal), else songs drawn
/// from the library's own tags.
fn by_tags(db: &DbHandle, tags: &[&str], years: Option<(i32, i32)>, at: &Situation) -> AppResult<Option<SiriPlay>> {
    let years = years.or_else(|| tags.iter().find_map(|t| decade(t)));
    let tags: Vec<&str> = tags.iter().copied().filter(|t| decade(t).is_none()).collect();
    let wanted: HashSet<String> = tags.iter().flat_map(|t| tag_forms(t)).collect();
    if wanted.is_empty() && years.is_none() {
        return Ok(None);
    }
    if years.is_none()
        && at.offline.is_none()
        && let Some(m) = mixes(db)?
            .into_iter()
            .find(|m| m.tag.as_deref().is_some_and(|t| tag_forms(t).any(|f| wanted.contains(&f))) || wanted.contains(&bare(&m.title)))
    {
        return Ok(Some(play(context(ContextKind::Mix, &m.id), m.title)));
    }
    let title = match (tags.first(), years) {
        (Some(t), Some(y)) => format!("{t} from {}", years_said(y)),
        (Some(t), None) => t.to_string(),
        (None, Some(y)) => format!("music from {}", years_said(y)),
        (None, None) => return Ok(None),
    };
    drawn(db, &wanted, years, None, at, &title)
}

/// Songs drawn at random from the ones with any of the tags, from those
/// years, by that artist (each when asked for), and on the phone with no
/// signal; None when there are none.
fn drawn(
    db: &DbHandle,
    wanted: &HashSet<String>,
    years: Option<(i32, i32)>,
    artist_id: Option<&str>,
    at: &Situation,
    title: &str,
) -> AppResult<Option<SiriPlay>> {
    let has = |json: &str| {
        json != "[]"
            && serde_json::from_str::<Vec<String>>(json)
                .unwrap_or_default()
                .iter()
                .any(|t| tag_forms(t).any(|f| wanted.contains(&f)))
    };
    let ids = db.read(|c| {
        // Albums from the years and by the artist, and whether the album
        // itself has the tag.
        let mut albums = std::collections::HashMap::new();
        let mut st = c.prepare_cached("SELECT id, artist_id, year, genres, styles, moods FROM albums")?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let year: Option<i32> = r.get(2)?;
            if years.is_some_and(|(from, to)| year.is_none_or(|y| y < from || y > to)) {
                continue;
            }
            if artist_id.is_some_and(|a| r.get_ref(1).ok().and_then(|v| v.as_str().ok()) != Some(a)) {
                continue;
            }
            let tagged = wanted.is_empty() || has(&r.get::<_, String>(3)?) || has(&r.get::<_, String>(4)?) || has(&r.get::<_, String>(5)?);
            albums.insert(r.get::<_, String>(0)?, tagged);
        }
        let mut ids: Vec<String> = Vec::new();
        let mut st = c.prepare_cached("SELECT id, album_id, genres FROM tracks ORDER BY random()")?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let Some(tagged) = albums.get(&r.get::<_, String>(1)?) else { continue };
            if !tagged && !has(&r.get::<_, String>(2)?) {
                continue;
            }
            let id: String = r.get(0)?;
            if at.offline.as_ref().is_some_and(|k| !k.tracks.contains(&id)) {
                continue;
            }
            ids.push(id);
            if ids.len() == super::SHUFFLE_MAX {
                break;
            }
        }
        Ok(ids)
    })?;
    Ok((!ids.is_empty()).then(|| SiriPlay { shuffle: true, ..play(tracks(ids), title) }))
}

/// Letters and digits only: "Hip-Hop", "hip hop" and "hiphop" are one tag.
fn bare(s: &str) -> String {
    searchtext::normalize(s).chars().filter(|c| c.is_alphanumeric()).collect()
}

/// Words too common to tell two titles apart.
const STOP_WORDS: &[&str] = &["the", "a", "an", "of", "and", "in", "on", "to", "my", "by", "for", "it", "is"];

/// A name's words as search reads them: no accents, "A$AP" and "ASAP" one
/// word, "pt. 2" and "part two" the same.
fn split(s: &str) -> Vec<String> {
    searchtext::words(s).iter().map(|w| searchtext::canon(&w.text).to_string()).collect()
}

/// The words of `name` that tell titles apart, each once. Numbers do:
/// "Part 1" isn't "Part 2".
fn telling(name: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for w in split(name) {
        if (w.chars().count() > 1 || is_number(&w)) && !STOP_WORDS.contains(&w.as_str()) && !out.contains(&w) {
            out.push(w);
        }
    }
    out
}

fn is_number(w: &str) -> bool {
    !w.is_empty() && w.bytes().all(|b| b.is_ascii_digit())
}

fn shares_a_word(title: &str, name: &str) -> bool {
    let t = split(title);
    let mut want = telling(name);
    // A number in common says nothing, unless it's all there is.
    if want.iter().any(|w| !is_number(w)) {
        want.retain(|w| !is_number(w));
    }
    if want.is_empty() {
        return !t.is_empty() && t == split(name);
    }
    want.iter().any(|w| t.contains(w))
}

/// Every telling word of `name` is in `title` (or, when it has none, the
/// two are the same words).
fn has_all_words(title: &str, name: &str) -> bool {
    let t = split(title);
    let want = telling(name);
    if want.is_empty() {
        return !t.is_empty() && t == split(name);
    }
    want.iter().all(|w| t.contains(w))
}

/// Words an edition adds to a title: "Currents (Deluxe)", "Thriller 25th
/// Anniversary", "Yesterday - Remastered 2009".
const EDITION_WORDS: &[&str] = &[
    "deluxe", "edition", "version", "remaster", "remastered", "remasters", "anniversary", "expanded", "bonus", "track", "tracks", "original",
    "explicit", "clean", "mono", "stereo", "album", "single", "ep", "special", "complete", "digital", "super",
];

/// A title without the guests on it: "Father Stretch (feat. Kid Cudi)".
fn without_guests(title: &str) -> String {
    let low = title.to_lowercase();
    if low.len() != title.len() {
        return title.trim().to_string();
    }
    let cut = ["(feat", "[feat", "(ft", "[ft", "(with ", "[with ", " feat. ", " feat ", " ft. ", " ft ", " featuring "]
        .iter()
        .filter_map(|m| low.find(m))
        .filter(|at| !low[..*at].trim().is_empty())
        .min();
    match cut {
        // What comes after the brackets stays ("Song (feat. X) [Remix]").
        Some(at) if matches!(low.as_bytes()[at], b'(' | b'[') => {
            let close = low[at..].find([')', ']']).map_or(title.len(), |i| at + i + 1);
            match (title.get(..at), title.get(close..)) {
                (Some(before), Some(after)) => format!("{} {}", before.trim(), after.trim()).trim().to_string(),
                _ => title.trim().to_string(),
            }
        }
        Some(at) => title.get(..at).unwrap_or(title).trim().to_string(),
        None => title.trim().to_string(),
    }
}

/// A title up to its first bracket: "1989 (Taylor's Version)".
fn before_brackets(title: &str) -> &str {
    title.find(['(', '[']).map_or(title, |at| title[..at].trim())
}

/// `title` is `name` however it's spelled, guests and brackets aside.
fn is_named(title: &str, name: &str) -> bool {
    let plain = without_guests(title);
    [title, &plain, before_brackets(title)].iter().any(|t| searchtext::spelled_like(name, t))
}

/// `title` is what someone means by `name`: the same name however it's
/// spelled, the name with an edition or a guest after it, or at least two
/// telling words of it, all there ("less i know better"). One word alone
/// has to be the whole title: "Stronger" isn't "Stronger Than Me".
fn is_called(title: &str, name: &str) -> bool {
    if is_named(title, name) {
        return true;
    }
    let plain = without_guests(title);
    if telling(name).len() >= 2 && has_all_words(title, name) {
        return true;
    }
    let (t, n) = (split(&plain), split(name));
    let edition = |w: &String| {
        EDITION_WORDS.contains(&w.as_str()) || w.trim_end_matches(|c: char| c.is_ascii_alphabetic()).parse::<u32>().is_ok_and(|y| y >= 5)
    };
    !n.is_empty() && t.len() > n.len() && t.starts_with(&n) && t[n.len()..].iter().all(edition)
}

/// `credit` ("Kanye West", "JAY-Z & Kanye West") is or has the artist
/// heard: one of the names on it, or the start of one ("Kendrick", "Tyler").
/// The end of one isn't: "Drake" isn't Nick Drake.
fn is_artist(credit: &str, heard: &str) -> bool {
    use crate::share::matching::artist_names;
    if searchtext::spelled_like(heard, credit) {
        return true;
    }
    let names = artist_names(credit);
    let on_it = |one: &str| {
        let n = split(one).len();
        names.iter().any(|name| {
            let start: Vec<String> = split(name).into_iter().take(n).collect();
            n > 0 && (searchtext::spelled_like(one, name) || (start.len() == n && searchtext::spelled_like(one, &start.join(" "))))
        })
    };
    let heard = artist_names(heard);
    !heard.is_empty() && heard.iter().all(|h| on_it(h))
}

fn song(t: &crate::model::Track) -> SiriPlay {
    let by = t.track_artist.clone().unwrap_or_else(|| t.artist_title.clone());
    SiriPlay { start_track_id: Some(t.id.clone()), ..play(context(ContextKind::Album, &t.album_id), format!("{} by {by}", t.title)) }
}

fn album(a: &crate::model::Album) -> SiriPlay {
    play(context(ContextKind::Album, &a.id), format!("{} by {}", a.title, a.artist_title))
}

fn artist(a: &crate::model::Artist) -> SiriPlay {
    play(context(ContextKind::Artist, &a.id), a.title.clone())
}

fn playlist(p: &crate::model::Playlist) -> SiriPlay {
    play(context(ContextKind::Playlist, &p.id), p.title.clone())
}

/// The song a like, dislike or "add this to my playlist" is about: the one
/// Siri named, else the one playing. The id and how Siri says it.
pub fn song_for(db: &DbHandle, ask: &SiriAsk, playing: Option<&Playing>) -> AppResult<Option<(String, String)>> {
    let Some(name) = ask.name().filter(|_| !ask.this) else {
        return Ok(playing.map(|p| (p.track_id.clone(), p.title.clone())));
    };
    // "I like the album Donda": not a song, and not the playing one either.
    if !matches!(ask.kind, SiriKind::Song | SiriKind::Unknown) {
        return Ok(None);
    }
    let query = match ask.artist() {
        Some(a) => format!("{name} {a}"),
        None => name.to_string(),
    };
    let found = crate::db::search::search(db, &query, SearchFilter::Songs, Some(5))?;
    Ok(found.songs.into_iter().find(|t| has_all_words(&t.title, name)).map(|t| (t.id, t.title)))
}

/// The playlist called `name` ("Road Trip", "my road trip playlist").
pub fn playlist_named(db: &DbHandle, name: &str) -> AppResult<Option<(String, String)>> {
    let n = words(name);
    let n = n.strip_prefix("my ").unwrap_or(&n);
    let n = n.strip_suffix(" playlist").unwrap_or(n).trim().to_string();
    if n.is_empty() {
        return Ok(None);
    }
    let found = crate::db::search::search(db, &n, SearchFilter::Playlists, Some(5))?;
    // Smart playlists can't take songs.
    Ok(found.playlists.into_iter().find(|p| !p.smart && has_all_words(&p.title, &n)).map(|p| (p.id, p.title)))
}

/// What "I don't like this song" does: hide it (with the setting on) and
/// skip it (when it's the one playing). Nothing to do is a failure for Siri.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dislike {
    pub hide: bool,
    pub skip: bool,
}

pub fn dislike(hides: bool, playing: bool) -> Option<Dislike> {
    (hides || playing).then_some(Dislike { hide: hides, skip: playing })
}

/// Whether Siri knew what it heard: a song or album, or who it's by. Then a
/// name that's only close to something in the library is worth looking up
/// before the close one plays; a bare phrase isn't, or "road trip tunes"
/// would get a song called that instead of playing your playlist.
pub fn named_well(ask: &SiriAsk) -> bool {
    ask.artist().is_some() || matches!(ask.kind, SiriKind::Song | SiriKind::Album | SiriKind::Artist)
}

/// What to look for among music you don't have when the library has nothing
/// ("play Middle Child on Platter"): the name, and the artist when Siri
/// heard one. None for playlists, genres, stations and the library's own
/// names.
pub fn catalogue_query(ask: &SiriAsk) -> Option<String> {
    if !matches!(ask.kind, SiriKind::Song | SiriKind::Album | SiriKind::Artist | SiriKind::Unknown) || ask.this {
        return None;
    }
    let Some(name) = ask.name() else {
        // "Play something by X" with X not in the library.
        return ask.artist().map(str::to_string);
    };
    if is_liked(name) || is_everything(name) {
        return None;
    }
    Some(match ask.artist() {
        Some(a) => format!("{name} {a}"),
        None => name.to_string(),
    })
}

/// The first catalogue song that is the one asked for, as a tap: for a song
/// its title has every telling word of the name; for an album its album
/// does; for an artist (no name) it's theirs, and the first is their
/// best-known. When Siri heard an artist, the song is by them.
pub fn tap_for(ask: &SiriAsk, songs: &[crate::discover::CatSong]) -> Option<crate::lidarr::tap::TapInput> {
    let (by, name) = match (ask.kind, ask.name()) {
        (SiriKind::Artist, Some(n)) => (Some(ask.artist().unwrap_or(n)), None),
        (_, None) => (ask.artist(), None),
        (_, Some(n)) => (ask.artist(), Some(n)),
    };
    by.or(name)?;
    let s = songs.iter().find(|s| {
        let named = match (ask.kind, name) {
            (_, None) => true,
            (SiriKind::Album, Some(n)) => s.album.as_deref().is_some_and(|a| has_all_words(a, n)),
            (_, Some(n)) => has_all_words(&s.title, n),
        };
        named && by.is_none_or(|a| has_all_words(&s.artist, a))
    })?;
    Some(crate::lidarr::tap::TapInput {
        title: s.title.clone(),
        artist: s.artist.clone(),
        artist_mbid: s.artist_mbid.clone(),
        album: s.album.clone(),
        release_group_id: s.release_group_id.clone(),
        duration_ms: s.duration_ms,
        thumb: s.thumb.clone(),
        ..Default::default()
    })
}

/// How getting a song for Siri went within the time Siri waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Getting {
    /// It's on its way (or, for someone the server is shared with, asked for).
    Started,
    /// Nothing among music you don't have fits.
    NothingFits,
    Failed,
    /// Siri's wait ran out first; the get carries on.
    StillGoing,
}

/// Runs `get` on its own task and waits up to `wait` for how it went. The
/// wait running out doesn't stop the get.
pub async fn get_within<F>(get: F, wait: std::time::Duration) -> Getting
where
    F: std::future::Future<Output = AppResult<bool>> + Send + 'static,
{
    let task = tokio::spawn(get);
    match tokio::time::timeout(wait, task).await {
        Ok(Ok(Ok(true))) => Getting::Started,
        Ok(Ok(Ok(false))) => Getting::NothingFits,
        Ok(Ok(Err(e))) => {
            tracing::warn!("Siri: the song couldn't be got: {e}");
            Getting::Failed
        }
        Ok(Err(e)) => {
            tracing::warn!("Siri: the get stopped: {e}");
            Getting::Failed
        }
        Err(_) => {
            tracing::info!("Siri: still getting the song after Siri's wait");
            Getting::StillGoing
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::db::fake::{self, FakeLibrary, FakeSource};
    use crate::db::source::LibrarySource;

    fn asked(name: &str, artist: Option<&str>, kind: SiriKind) -> SiriAsk {
        SiriAsk { name: Some(name.into()), artist: artist.map(Into::into), kind, ..Default::default() }
    }

    fn cat(title: &str, artist: &str) -> crate::discover::CatSong {
        crate::discover::CatSong {
            recording_id: format!("r-{title}"),
            title: title.into(),
            artist: artist.into(),
            artist_mbid: None,
            album: Some(format!("{title} album")),
            release_group_id: Some(format!("rg-{title}")),
            duration_ms: Some(200_000),
            thumb: None,
        }
    }

    #[test]
    fn a_song_the_library_lacks_is_looked_for_and_tapped() {
        assert_eq!(catalogue_query(&asked("Middle Child", None, SiriKind::Song)).as_deref(), Some("Middle Child"));
        assert_eq!(catalogue_query(&asked("Middle Child", Some("J. Cole"), SiriKind::Unknown)).as_deref(), Some("Middle Child J. Cole"));
        assert_eq!(catalogue_query(&asked("my liked songs", None, SiriKind::Song)), None);
        assert_eq!(catalogue_query(&asked("Road Trip", None, SiriKind::Playlist)), None);
        assert_eq!(catalogue_query(&asked("hip hop", None, SiriKind::Genre)), None);
        let songs = [cat("Childhood", "Someone Else"), cat("Middle Child", "J. Cole")];
        let t = tap_for(&asked("Middle Child", Some("J. Cole"), SiriKind::Song), &songs).unwrap();
        assert_eq!((t.title.as_str(), t.artist.as_str(), t.release_group_id.as_deref()), ("Middle Child", "J. Cole", Some("rg-Middle Child")));
        // Without an artist the first match wins; a wrong artist or name finds nothing.
        assert_eq!(tap_for(&asked("Middle Child", None, SiriKind::Song), &songs[1..]).unwrap().artist, "J. Cole");
        assert!(tap_for(&asked("Middle Child", Some("Drake"), SiriKind::Song), &songs).is_none());
        assert!(tap_for(&asked("Wet Dreamz", None, SiriKind::Song), &songs).is_none());
    }

    #[test]
    fn a_catalogue_tap_needs_every_word_and_the_whole_artist() {
        // One shared word isn't the song asked for.
        let songs = [cat("Middle Child", "J. Cole")];
        assert!(tap_for(&asked("Child of Mine", None, SiriKind::Unknown), &songs).is_none());
        // "Ye" is not "Kanye": artists match by whole words.
        let songs = [cat("Runaway", "Kanye West")];
        assert!(tap_for(&asked("Runaway", Some("Ye"), SiriKind::Song), &songs).is_none());
        assert!(tap_for(&asked("Runaway", Some("kanye"), SiriKind::Song), &songs).is_some());
    }

    #[test]
    fn albums_and_artists_you_dont_have_are_got_through_a_song() {
        let mut donda = cat("Jail", "Kanye West");
        donda.album = Some("Donda".into());
        let songs = [cat("Runaway", "Kanye West"), donda];
        assert_eq!(catalogue_query(&asked("Donda", Some("Kanye West"), SiriKind::Album)).as_deref(), Some("Donda Kanye West"));
        let t = tap_for(&asked("Donda", None, SiriKind::Album), &songs).unwrap();
        assert_eq!((t.title.as_str(), t.album.as_deref()), ("Jail", Some("Donda")));
        // An artist: their first (best-known) song, which gets its album.
        let t = tap_for(&asked("Kanye West", None, SiriKind::Artist), &songs).unwrap();
        assert_eq!(t.title, "Runaway");
        let by = SiriAsk { artist: Some("Kanye West".into()), ..Default::default() };
        assert_eq!(catalogue_query(&by).as_deref(), Some("Kanye West"));
        assert_eq!(tap_for(&by, &songs).unwrap().title, "Runaway");
        assert!(tap_for(&asked("Drake", None, SiriKind::Artist), &songs).is_none());
    }

    async fn library() -> (DbHandle, tempfile::TempDir) {
        let mut lib = FakeLibrary { sections: fake::generated(0, 0, 0).sections, ..Default::default() };
        let ye = fake::artist("10", "Kanye West");
        let tame = fake::artist("11", "Tame Impala");
        let wtt = fake::album("20", "Watch the Throne", &ye, 2011, Some("album"), &[]);
        let curr = fake::album("21", "Currents", &tame, 2015, Some("album"), &[]);
        let donda = fake::album("22", "Donda", &ye, 2021, Some("album"), &[]);
        lib.tracks.push(fake::track("30", "Otis", &wtt, 1, 1));
        lib.tracks.push(fake::track("31", "Niggas in Paris", &wtt, 1, 2));
        lib.tracks.push(fake::track("32", "Let It Happen", &curr, 1, 1));
        lib.tracks.push(fake::track("33", "The Less I Know the Better", &curr, 1, 2));
        lib.tracks.push(fake::track("34", "Jail", &donda, 1, 1));
        lib.albums = vec![wtt, curr, donda];
        lib.artists = vec![ye, tame];
        lib.playlists.push((fake::playlist("40", "Road Trip", 2), vec!["30".into(), "32".into()]));
        let dir = tempfile::tempdir().unwrap();
        let db = DbHandle::open(dir.path().join("library.db")).unwrap();
        let src = Arc::new(FakeSource::new(lib));
        db.sync_once(src as Arc<dyn LibrarySource>, true).await.unwrap();
        db.write(|c| {
            for (i, (id, kind, title, tag)) in [
                ("m1", "daily", "Daily Mix 1", None),
                ("m2", "daily", "Daily Mix 2", None),
                ("m3", "genre", "Hip-Hop Mix", Some("Hip-Hop")),
                ("m4", "mood", "Chill Mix", Some("Chill")),
            ]
            .into_iter()
            .enumerate()
            {
                c.execute(
                    "INSERT INTO mixes (id, kind, position, title, description, color, tag, day, generated_at)
                     VALUES (?1, ?2, ?3, ?4, '', '#000000', ?5, '2026-10-21', 0)",
                    rusqlite::params![id, kind, i as i64, title, tag],
                )?;
            }
            Ok(())
        })
        .unwrap();
        (db, dir)
    }

    fn all() -> AppResult<PlayContext> {
        Ok(PlayContext { kind: ContextKind::Tracks, id: None, track_ids: Some(vec!["30".into()]) })
    }

    fn ask(name: &str, kind: SiriKind) -> SiriAsk {
        SiriAsk { name: Some(name.into()), kind, ..Default::default() }
    }

    fn answer(db: &DbHandle, a: &SiriAsk, at: &Situation) -> Option<SiriAnswer> {
        // As a request goes when there's nothing to get.
        let sure = resolve(db, a, at, Match::Sure, all).unwrap();
        sure.or_else(|| resolve(db, a, at, Match::Close, all).unwrap())
    }

    fn played(db: &DbHandle, a: &SiriAsk) -> SiriPlay {
        played_at(db, a, &Situation::default())
    }

    fn played_at(db: &DbHandle, a: &SiriAsk, at: &Situation) -> SiriPlay {
        match answer(db, a, at) {
            Some(SiriAnswer::Play(p)) => p,
            other => panic!("expected something to play for {a:?}, got {other:?}"),
        }
    }

    fn playing() -> Situation {
        Situation { playing: Some(Playing { track_id: "32".into(), title: "Let It Happen".into() }), ..Default::default() }
    }

    #[test]
    fn common_words_dont_make_a_match() {
        assert!(!shares_a_word("The Less I Know the Better", "The Wall"));
        assert!(shares_a_word("The Less I Know the Better", "less i know"));
        assert!(shares_a_word("Otis", "otis"));
        assert!(has_all_words("The Less I Know the Better", "less i know better"));
        assert!(!has_all_words("Middle Child", "child of mine"));
        assert!(has_all_words("It", "it"), "a title of only common words matches itself");
    }

    #[test]
    fn siri_values_map() {
        assert_eq!(SiriKind::from_media_type(1), SiriKind::Song);
        assert_eq!(SiriKind::from_media_type(2), SiriKind::Album);
        assert_eq!(SiriKind::from_media_type(3), SiriKind::Artist);
        assert_eq!(SiriKind::from_media_type(4), SiriKind::Genre);
        assert_eq!(SiriKind::from_media_type(5), SiriKind::Playlist);
        assert_eq!(SiriKind::from_media_type(17), SiriKind::Station);
        assert_eq!(SiriKind::from_media_type(0), SiriKind::Unknown);
        assert_eq!(SiriKind::from_media_type(18), SiriKind::Unknown);
        assert_eq!(SiriQueue::from_location(2), SiriQueue::Next);
        assert_eq!(SiriQueue::from_location(3), SiriQueue::Later);
        assert_eq!(SiriQueue::from_location(1), SiriQueue::Now);
        assert_eq!(SiriSort::from_order(1), SiriSort::Newest);
        assert_eq!(SiriSort::from_order(5), SiriSort::Popular);
        assert_eq!(SiriSort::from_order(3), SiriSort::Any);
        assert_eq!(repeat_from(1), Some(Repeat::Off));
        assert_eq!(repeat_from(2), Some(Repeat::All));
        assert_eq!(repeat_from(3), Some(Repeat::One));
        assert_eq!(repeat_from(0), None);
    }

    #[tokio::test]
    async fn an_album_by_name_plays_the_album() {
        let (db, _d) = library().await;
        let p = played(&db, &ask("Watch the Throne", SiriKind::Album));
        assert_eq!(p.context, context(ContextKind::Album, "20"));
        assert_eq!(p.title, "Watch the Throne by Kanye West");
        // Siri didn't say what it is: the best match still wins.
        let p = played(&db, &ask("currents", SiriKind::Unknown));
        assert_eq!(p.context, context(ContextKind::Album, "21"));
    }

    #[tokio::test]
    async fn a_song_plays_within_its_album_from_that_song() {
        let (db, _d) = library().await;
        let p = played(&db, &ask("let it happen", SiriKind::Song));
        assert_eq!(p.context, context(ContextKind::Album, "21"));
        assert_eq!(p.start_track_id.as_deref(), Some("32"));
    }

    #[tokio::test]
    async fn an_artist_on_shuffle() {
        let (db, _d) = library().await;
        // "Play Kanye West on shuffle on Platter".
        let p = played(&db, &SiriAsk { name: Some("Kanye West".into()), kind: SiriKind::Artist, shuffle: true, ..Default::default() });
        assert_eq!(p.context, context(ContextKind::Artist, "10"));
        assert!(p.shuffle);
        assert_eq!(p.queue, SiriQueue::Now);
    }

    #[tokio::test]
    async fn artists_and_playlists() {
        let (db, _d) = library().await;
        let p = played(&db, &ask("road trip", SiriKind::Playlist));
        assert_eq!(p.context, context(ContextKind::Playlist, "40"));
        // "Play something by Kanye West".
        let p = played(&db, &SiriAsk { artist: Some("Kanye West".into()), ..Default::default() });
        assert_eq!(p.context, context(ContextKind::Artist, "10"));
    }

    #[tokio::test]
    async fn liked_songs_and_everything() {
        let (db, _d) = library().await;
        for name in ["Liked Songs", "my liked songs", "favorites"] {
            let p = played(&db, &ask(name, SiriKind::Playlist));
            assert_eq!(p.context, context(ContextKind::Liked, "liked"), "{name}");
        }
        let p = played(&db, &SiriAsk { name: Some("my library".into()), shuffle: true, ..Default::default() });
        assert_eq!(p.context.kind, ContextKind::Tracks);
        assert!(p.shuffle);
    }

    #[tokio::test]
    async fn play_something_carries_on_or_plays_the_first_mix() {
        let (db, _d) = library().await;
        let paused = Situation { can_resume: true, ..Default::default() };
        assert_eq!(answer(&db, &SiriAsk::default(), &paused), Some(SiriAnswer::Resume));
        // Nothing to carry on with (a cold start with no saved queue): the first mix.
        let p = played(&db, &SiriAsk { resume: true, ..Default::default() });
        assert_eq!(p.context, context(ContextKind::Mix, "m1"));
        let p = played(&db, &SiriAsk::default());
        assert_eq!(p.context, context(ContextKind::Mix, "m1"));
        // "Shuffle some music": everything, shuffled.
        let p = played_at(&db, &SiriAsk { shuffle: true, ..Default::default() }, &paused);
        assert_eq!(p.context.kind, ContextKind::Tracks);
        assert!(p.shuffle);
    }

    #[tokio::test]
    async fn mixes_by_name_genre_and_mood() {
        let (db, _d) = library().await;
        assert_eq!(played(&db, &ask("Daily Mix 2", SiriKind::Playlist)).context, context(ContextKind::Mix, "m2"));
        assert_eq!(played(&db, &ask("my daily mix 2", SiriKind::Unknown)).context, context(ContextKind::Mix, "m2"));
        // "Play hip hop" as a genre, or as genre names on an open request.
        assert_eq!(played(&db, &ask("hip hop", SiriKind::Genre)).context, context(ContextKind::Mix, "m3"));
        // Siri's compound genre names.
        let p = played(&db, &SiriAsk { genres: vec!["Hip-Hop/Rap".into()], ..Default::default() });
        assert_eq!(p.context, context(ContextKind::Mix, "m3"));
        let p = played(&db, &SiriAsk { genres: vec!["R&B/Soul".into(), "Chill".into()], ..Default::default() });
        assert_eq!(p.context, context(ContextKind::Mix, "m4"));
        // A genre with no mix of its own falls back to the name search.
        assert_eq!(played(&db, &ask("road trip", SiriKind::Genre)).context, context(ContextKind::Playlist, "40"));
        let p = played(&db, &SiriAsk { moods: vec!["chill".into()], ..Default::default() });
        assert_eq!(p.context, context(ContextKind::Mix, "m4"));
        assert_eq!(answer(&db, &ask("polka", SiriKind::Genre), &Situation::default()), None);
    }

    #[tokio::test]
    async fn the_newest_album() {
        let (db, _d) = library().await;
        let newest = SiriAsk { artist: Some("Kanye West".into()), kind: SiriKind::Album, sort: SiriSort::Newest, ..Default::default() };
        assert_eq!(played(&db, &newest).context, context(ContextKind::Album, "22"));
        // Siri heard the artist as the name.
        let newest = SiriAsk { sort: SiriSort::Newest, ..ask("Kanye West", SiriKind::Album) };
        assert_eq!(played(&db, &newest).context, context(ContextKind::Album, "22"));
    }

    #[tokio::test]
    async fn more_like_this_is_radio() {
        let (db, _d) = library().await;
        let p = played_at(&db, &SiriAsk { this: true, ..Default::default() }, &playing());
        assert_eq!(p.context, context(ContextKind::Radio, "track:32"));
        assert_eq!(p.title, "music like Let It Happen");
        let p = played(&db, &ask("Tame Impala", SiriKind::Station));
        assert_eq!(p.context, context(ContextKind::Radio, "artist:11"));
        // Nothing playing: like "play something".
        assert_eq!(played(&db, &SiriAsk { this: true, ..Default::default() }).context.kind, ContextKind::Mix);
    }

    #[tokio::test]
    async fn queue_and_repeat_come_along() {
        let (db, _d) = library().await;
        let now = playing();
        let p = played_at(&db, &SiriAsk { queue: SiriQueue::Next, ..ask("Otis", SiriKind::Song) }, &now);
        assert_eq!((p.queue, p.start_track_id.as_deref()), (SiriQueue::Next, Some("30")));
        let p = played_at(&db, &SiriAsk { queue: SiriQueue::Later, ..ask("Currents", SiriKind::Album) }, &now);
        assert_eq!(p.queue, SiriQueue::Later);
        // Nothing in the player: "play Otis next" plays it.
        let p = played(&db, &SiriAsk { queue: SiriQueue::Next, ..ask("Otis", SiriKind::Song) });
        assert_eq!(p.queue, SiriQueue::Now);
        // A song on repeat repeats that song; anything else repeats it all.
        let p = played(&db, &SiriAsk { repeat: Some(Repeat::All), ..ask("Otis", SiriKind::Song) });
        assert_eq!(p.repeat, Some(Repeat::One));
        let p = played(&db, &SiriAsk { repeat: Some(Repeat::All), ..ask("Currents", SiriKind::Album) });
        assert_eq!(p.repeat, Some(Repeat::All));
        assert_eq!(played(&db, &ask("Currents", SiriKind::Album)).repeat, None);
    }

    #[tokio::test]
    async fn with_no_signal_only_whats_on_the_phone() {
        let (db, _d) = library().await;
        let kept = Kept {
            items: [(crate::downloads::store::ItemKind::Album, "21".to_string())].into(),
            tracks: ["32".to_string()].into(),
            ..Default::default()
        };
        let off = Situation { offline: Some(kept), ..Default::default() };
        assert_eq!(played_at(&db, &ask("Currents", SiriKind::Album), &off).context, context(ContextKind::Album, "21"));
        assert_eq!(played_at(&db, &ask("let it happen", SiriKind::Song), &off).start_track_id.as_deref(), Some("32"));
        assert_eq!(answer(&db, &ask("Watch the Throne", SiriKind::Album), &off), None);
        assert_eq!(answer(&db, &ask("Otis", SiriKind::Song), &off), None);
        // "Play something": the downloads (as the caller draws them with no
        // signal), not a mix drawn from the server.
        let downloads = || Ok(PlayContext { kind: ContextKind::Tracks, id: None, track_ids: Some(vec!["32".into()]) });
        let p = resolve(&db, &SiriAsk::default(), &off, Match::Sure, downloads).unwrap();
        assert!(matches!(p, Some(SiriAnswer::Play(p)) if p.context.kind == ContextKind::Tracks && p.shuffle));
    }

    #[tokio::test]
    async fn nothing_by_that_name_is_none_or_the_artist() {
        let (db, _d) = library().await;
        assert_eq!(answer(&db, &ask("Bohemian Rhapsody", SiriKind::Song), &Situation::default()), None);
        let p = played(&db, &SiriAsk { name: Some("Unknown Song".into()), artist: Some("Tame Impala".into()), kind: SiriKind::Song, ..Default::default() });
        assert_eq!(p.context, context(ContextKind::Artist, "11"));
    }

    #[tokio::test]
    async fn a_slow_get_carries_on_after_siris_wait() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;
        let done = Arc::new(AtomicBool::new(false));
        let d = done.clone();
        let slow = async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            d.store(true, Ordering::SeqCst);
            Ok(true)
        };
        assert_eq!(get_within(slow, Duration::from_millis(20)).await, Getting::StillGoing);
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(done.load(Ordering::SeqCst), "the tap wasn't cancelled");
        assert_eq!(get_within(async { Ok(true) }, Duration::from_secs(1)).await, Getting::Started);
        assert_eq!(get_within(async { Ok(false) }, Duration::from_secs(1)).await, Getting::NothingFits);
        let failed = async { Err(crate::error::AppError::Invalid("Lidarr can't be reached".into())) };
        assert_eq!(get_within(failed, Duration::from_secs(1)).await, Getting::Failed);
    }

    #[test]
    fn a_dislike_hides_and_skips_as_set() {
        assert_eq!(dislike(true, true), Some(Dislike { hide: true, skip: true }));
        assert_eq!(dislike(true, false), Some(Dislike { hide: true, skip: false }));
        assert_eq!(dislike(false, true), Some(Dislike { hide: false, skip: true }));
        assert_eq!(dislike(false, false), None, "just skip, and it isn't playing: nothing to do");
    }

    #[tokio::test]
    async fn likes_and_playlists_find_their_song() {
        let (db, _d) = library().await;
        let now = playing();
        let this = SiriAsk { this: true, ..Default::default() };
        assert_eq!(song_for(&db, &this, now.playing.as_ref()).unwrap(), Some(("32".into(), "Let It Happen".into())));
        assert_eq!(song_for(&db, &SiriAsk::default(), None).unwrap(), None, "nothing playing");
        let named = song_for(&db, &ask("the less i know the better", SiriKind::Song), now.playing.as_ref()).unwrap();
        assert_eq!(named.map(|s| s.0).as_deref(), Some("33"));
        assert_eq!(song_for(&db, &ask("Bohemian Rhapsody", SiriKind::Song), now.playing.as_ref()).unwrap(), None);
        // A named album isn't a song, and isn't the playing one.
        assert_eq!(song_for(&db, &ask("Currents", SiriKind::Album), now.playing.as_ref()).unwrap(), None);
        assert_eq!(playlist_named(&db, "my road trip playlist").unwrap().map(|p| p.0).as_deref(), Some("40"));
        assert_eq!(playlist_named(&db, "Road Trip").unwrap().map(|p| p.0).as_deref(), Some("40"));
        assert_eq!(playlist_named(&db, "gym").unwrap(), None);
    }

    /// What a request comes to when only sure matches count.
    fn sure(db: &DbHandle, a: &SiriAsk) -> Option<SiriPlay> {
        match resolve(db, a, &Situation::default(), Match::Sure, all).unwrap() {
            Some(SiriAnswer::Play(p)) => Some(p),
            _ => None,
        }
    }

    fn drawn_ids(p: &SiriPlay) -> Vec<&str> {
        let mut ids: Vec<&str> = p.context.track_ids.iter().flatten().map(String::as_str).collect();
        ids.sort_unstable();
        ids
    }

    #[test]
    fn a_title_is_called_by_its_name_however_its_written() {
        for (title, name) in [
            ("Beyoncé", "beyonce"),
            ("Praise the Lord (Da Shine) (feat. Skepta)", "Praise the Lord"),
            ("Currents (Deluxe)", "currents"),
            ("Thriller 25th Anniversary Edition", "Thriller"),
            ("Yesterday - Remastered 2009", "Yesterday"),
            ("The Less I Know the Better", "less i know better"),
            ("Father Stretch My Hands Pt. 1", "father stretch my hands part one"),
            ("1989 (Taylor's Version)", "1989"),
            ("x", "X"),
        ] {
            assert!(is_called(title, name), "{title} is {name}");
        }
        for (title, name) in [
            ("Father Stretch My Hands Pt. 1", "Father Stretch My Hands Pt. 2"),
            ("Led Zeppelin III", "Led Zeppelin II"),
            ("The Dark Side of the Moon", "Side to Side"),
        ] {
            assert!(!is_called(title, name), "{title} isn't {name}");
        }
        for (title, name) in [("Stronger Than Me", "Stronger"), ("Donda 2", "Donda"), ("Middle Child", "child of mine"), ("The Wall", "The")] {
            assert!(!is_called(title, name), "{title} isn't {name}");
        }
        assert_eq!(without_guests("Runaway (feat. Pusha T)"), "Runaway");
        assert_eq!(without_guests("Runaway (feat. Pusha T) [Remix]"), "Runaway [Remix]");
        assert_eq!(without_guests("Runaway ft. Pusha T"), "Runaway");
        assert_eq!(without_guests("(With You)"), "(With You)", "a title that starts that way keeps it");
        assert!(is_artist("JAŸ-Z & Kanye West", "Jay-Z"));
        assert!(is_artist("A$AP Rocky", "ASAP Rocky"));
        assert!(is_artist("Kendrick Lamar", "Kendrick"));
        assert!(is_artist("Tyler, The Creator", "Tyler"));
        assert!(is_artist("JAŸ-Z & Kanye West", "Kanye West and Jay-Z"));
        assert!(!is_artist("Nick Drake", "Drake"));
        assert!(!is_artist("TV on the Radio", "Radio"));
        assert!(!is_artist("James Taylor", "Taylor Swift"));
        // Letters whose length changes when lowered are left whole.
        assert_eq!(without_guests("ẞé(feat x) İ"), "ẞé(feat x) İ");
    }

    #[tokio::test]
    async fn a_song_you_dont_have_isnt_another_with_a_word_in_common() {
        let (db, _d) = library().await;
        // "Happen" is in "Let It Happen": near, so only after looking for the real one.
        assert_eq!(sure(&db, &ask("Happen", SiriKind::Song)), None);
        assert_eq!(played(&db, &ask("Happen", SiriKind::Song)).start_track_id.as_deref(), Some("32"));
        // Theirs, but not this song: it's looked for before the artist plays.
        let unknown = asked("Unknown Song", Some("Tame Impala"), SiriKind::Song);
        assert_eq!(sure(&db, &unknown), None);
        assert_eq!(played(&db, &unknown).context, context(ContextKind::Artist, "11"));
        // The right name by someone else isn't it.
        assert_eq!(sure(&db, &asked("Otis", Some("Otis Redding"), SiriKind::Song)), None);
        assert_eq!(sure(&db, &asked("Otis (feat. Otis Redding)", Some("Kanye West"), SiriKind::Song)).unwrap().start_track_id.as_deref(), Some("30"));
    }

    #[test]
    fn only_music_siri_knew_is_looked_up_past_a_close_match() {
        assert!(!named_well(&ask("road trip tunes", SiriKind::Unknown)));
        assert!(!named_well(&ask("road trip tunes", SiriKind::Playlist)));
        assert!(named_well(&ask("Jail", SiriKind::Song)));
        assert!(named_well(&asked("Jail", Some("Kanye West"), SiriKind::Unknown)));
    }

    #[tokio::test]
    async fn names_heard_whole_are_read_again() {
        let (db, _d) = library().await;
        let p = sure(&db, &ask("Jail by Kanye West", SiriKind::Unknown)).unwrap();
        assert_eq!(p.start_track_id.as_deref(), Some("34"));
        assert_eq!(sure(&db, &ask("the album Donda", SiriKind::Unknown)).unwrap().context, context(ContextKind::Album, "22"));
        assert_eq!(sure(&db, &ask("Road Trip playlist", SiriKind::Unknown)).unwrap().context, context(ContextKind::Playlist, "40"));
        assert_eq!(sure(&db, &ask("Tame Impala radio", SiriKind::Unknown)).unwrap().context, context(ContextKind::Radio, "artist:11"));
        assert_eq!(sure(&db, &ask("songs by Tame Impala", SiriKind::Unknown)).unwrap().context, context(ContextKind::Artist, "11"));
        assert_eq!(sure(&db, &ask("Tame Impala songs", SiriKind::Unknown)).unwrap().context, context(ContextKind::Artist, "11"));
        assert_eq!(sure(&db, &ask("Road Trip songs", SiriKind::Unknown)).unwrap().context, context(ContextKind::Playlist, "40"));
        assert_eq!(sure(&db, &ask("hip hop music", SiriKind::Unknown)).unwrap().context, context(ContextKind::Mix, "m3"));
        // Only the album heard.
        let only_album = SiriAsk { album: Some("Currents".into()), ..Default::default() };
        assert_eq!(sure(&db, &only_album).unwrap().context, context(ContextKind::Album, "21"));
        // Letters that change length when lowered don't break the cuts.
        assert_eq!(answer(&db, &ask("İ by İ", SiriKind::Song), &Situation::default()), None);
    }

    #[tokio::test]
    async fn the_song_on_the_album_asked_for() {
        let (db, _d) = library().await;
        db.write(|c| Ok(c.execute("UPDATE tracks SET title = 'Jail' WHERE id = '33'", [])?)).unwrap();
        let on = SiriAsk { album: Some("Donda".into()), ..ask("Jail", SiriKind::Song) };
        assert_eq!(sure(&db, &on).unwrap().start_track_id.as_deref(), Some("34"));
    }

    #[tokio::test]
    async fn genres_moods_and_years_come_from_the_librarys_tags() {
        let (db, _d) = library().await;
        db.write(|c| {
            c.execute_batch(
                r#"UPDATE albums SET genres = '["Jazz"]' WHERE id = '21';
                   UPDATE albums SET moods = '["Late Night"]' WHERE id = '22';
                   UPDATE tracks SET genres = '["R&B/Soul"]' WHERE id = '30';"#,
            )?;
            Ok(())
        })
        .unwrap();
        // No mix for jazz: the songs tagged with it.
        let p = played(&db, &ask("jazz", SiriKind::Genre));
        assert_eq!(drawn_ids(&p), ["32", "33"]);
        assert!(p.shuffle);
        assert_eq!(drawn_ids(&played(&db, &SiriAsk { genres: vec!["R&B".into()], ..Default::default() })), ["30"]);
        assert_eq!(drawn_ids(&played(&db, &SiriAsk { moods: vec!["late night".into()], ..Default::default() })), ["34"]);
        // Years, as a range or as a decade heard as a genre.
        let p = played(&db, &SiriAsk { years: Some((2010, 2019)), ..Default::default() });
        assert_eq!((drawn_ids(&p), p.title.as_str()), (vec!["30", "31", "32", "33"], "music from the 2010s"));
        assert_eq!(drawn_ids(&played(&db, &ask("2020s", SiriKind::Genre))), ["34"]);
        let p = played(&db, &SiriAsk { artist: Some("Kanye West".into()), years: Some((2011, 2011)), ..Default::default() });
        assert_eq!((drawn_ids(&p), p.title.as_str()), (vec!["30", "31"], "Kanye West from 2011"));
        assert_eq!(answer(&db, &SiriAsk { years: Some((1950, 1959)), ..Default::default() }, &Situation::default()), None);
        // With no signal, what's on the phone, not a mix.
        let off = Situation { offline: Some(Kept { tracks: ["32".to_string()].into(), ..Default::default() }), ..Default::default() };
        assert_eq!(drawn_ids(&played_at(&db, &ask("jazz", SiriKind::Genre), &off)), ["32"]);
    }

    #[test]
    fn a_date_range_is_its_years() {
        let none = isize::MAX;
        assert_eq!(years_from(1990, 1999), Some((1990, 1999)));
        assert_eq!(years_from(1990, 2000), Some((1990, 1999)));
        assert_eq!(years_from(2010, none), Some((2010, 2010)));
        assert_eq!(years_from(none, 2010), Some((2010, 2010)));
        assert_eq!(years_from(2015, 2012), Some((2012, 2015)));
        assert_eq!(years_from(none, none), None);
        assert_eq!(years_from(0, 0), None);
    }

    #[test]
    fn decades_are_heard_as_years() {
        assert_eq!(decade("90s"), Some((1990, 1999)));
        assert_eq!(decade("the 80's"), None);
        assert_eq!(decade("80's"), Some((1980, 1989)));
        assert_eq!(decade("2010s"), Some((2010, 2019)));
        assert_eq!(decade("00s"), Some((2000, 2009)));
        assert_eq!(decade("90s music"), Some((1990, 1999)));
        assert_eq!(decade("blues"), None);
        assert_eq!(decade("95s"), None);
    }

    #[tokio::test]
    async fn downloads_new_and_most_played_go_by_name() {
        let (db, _d) = library().await;
        assert_eq!(answer(&db, &ask("my downloads", SiriKind::Unknown), &Situation::default()), None, "nothing downloaded");
        db.write(|c| {
            c.execute_batch(
                "UPDATE tracks SET view_count = 0;
                 UPDATE tracks SET view_count = 9 WHERE id = '33'; UPDATE tracks SET view_count = 3 WHERE id = '30';",
            )?;
            Ok(())
        })
        .unwrap();
        let p = played(&db, &ask("my top songs", SiriKind::Playlist));
        assert_eq!(p.context.track_ids, Some(vec!["33".to_string(), "30".to_string()]));
        assert_eq!(drawn_ids(&played(&db, &ask("recently added", SiriKind::Playlist))).len(), 5);
    }

    #[tokio::test]
    async fn with_no_signal_the_downloaded_part_plays() {
        let (db, _d) = library().await;
        let off = Situation { offline: Some(Kept { tracks: ["30".to_string(), "32".to_string()].into(), ..Default::default() }), ..Default::default() };
        // Two songs on the phone, one of them Kanye's; the playlist has both.
        assert_eq!(drawn_ids(&played_at(&db, &ask("Kanye West", SiriKind::Artist), &off)), ["30"]);
        let p = played_at(&db, &ask("Road Trip", SiriKind::Playlist), &off);
        assert_eq!(p.context.track_ids, Some(vec!["30".to_string(), "32".to_string()]), "in the playlist's order");
        assert_eq!(answer(&db, &ask("Donda", SiriKind::Album), &off), None);
    }

    #[tokio::test]
    async fn with_no_signal_the_copy_on_the_phone_plays() {
        let (db, _d) = library().await;
        // The same song on two albums; only the second is downloaded.
        db.write(|c| Ok(c.execute("UPDATE tracks SET title = 'Otis' WHERE id = '34'", [])?)).unwrap();
        for id in ["30", "34"] {
            let off = Situation { offline: Some(Kept { tracks: [id.to_string()].into(), ..Default::default() }), ..Default::default() };
            for kind in [SiriKind::Song, SiriKind::Unknown] {
                assert_eq!(played_at(&db, &ask("Otis", kind), &off).start_track_id.as_deref(), Some(id), "{kind:?}");
            }
        }
    }

    #[tokio::test]
    async fn an_artist_said_with_the_name_counts_for_every_kind() {
        let (db, _d) = library().await;
        // A band and a playlist by that name, but someone else's song.
        for name in ["Tame Impala", "Road Trip"] {
            assert_eq!(sure(&db, &asked(name, Some("Beyonce"), SiriKind::Unknown)), None, "{name}");
        }
        assert_eq!(sure(&db, &asked("Tame Impala", Some("Tame Impala"), SiriKind::Unknown)).unwrap().context, context(ContextKind::Artist, "11"));
        // One word in common isn't a station for them.
        assert_eq!(sure(&db, &ask("West Coast radio", SiriKind::Unknown)), None);
    }

    #[tokio::test]
    async fn the_very_name_plays_over_a_more_played_sequel() {
        // "Watch the Throne 2", played far more, has every word of the name.
        let mut lib = FakeLibrary { sections: fake::generated(0, 0, 0).sections, ..Default::default() };
        let ye = fake::artist("10", "Kanye West");
        let one = fake::album("20", "Watch the Throne", &ye, 2011, Some("album"), &[]);
        let mut two = fake::album("29", "Watch the Throne 2", &ye, 2025, Some("album"), &[]);
        two.view_count = 500;
        two.last_viewed_at = Some(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64);
        lib.tracks.push(fake::track("30", "Otis", &one, 1, 1));
        let mut t = fake::track("39", "Lift Off", &two, 1, 1);
        t.view_count = 500;
        lib.tracks.push(t);
        lib.albums = vec![one, two];
        lib.artists = vec![ye];
        let dir = tempfile::tempdir().unwrap();
        let db = DbHandle::open(dir.path().join("library.db")).unwrap();
        db.sync_once(Arc::new(FakeSource::new(lib)) as Arc<dyn LibrarySource>, true).await.unwrap();
        assert_eq!(played(&db, &ask("Watch the Throne", SiriKind::Album)).context, context(ContextKind::Album, "20"));
        assert_eq!(played(&db, &ask("Watch the Throne 2", SiriKind::Album)).context, context(ContextKind::Album, "29"));
    }

    #[tokio::test]
    async fn a_mix_goes_by_part_of_its_name_when_nothing_else_fits() {
        let (db, _d) = library().await;
        let p = played(&db, &ask("my chill mix for tonight", SiriKind::Playlist));
        assert_eq!(p.context, context(ContextKind::Mix, "m4"));
    }

    #[tokio::test]
    async fn what_siri_was_told_about_plays_by_its_key() {
        let (db, _d) = library().await;
        for (kind, id) in [
            (ContextKind::Album, "20"),
            (ContextKind::Artist, "10"),
            (ContextKind::Playlist, "40"),
            (ContextKind::Mix, "m3"),
            (ContextKind::Liked, "liked"),
            (ContextKind::Radio, "track:32"),
        ] {
            let ctx = context(kind, id);
            let p = played(&db, &SiriAsk { key: key_of(&ctx, None), ..Default::default() });
            assert_eq!(p.context, ctx);
            assert!(!p.title.is_empty());
        }
        let song = SiriAsk { key: key_of(&context(ContextKind::Album, "21"), Some("32")), ..Default::default() };
        assert_eq!(played(&db, &song).start_track_id.as_deref(), Some("32"));
        assert_eq!(key_of(&tracks(vec!["30".into()]), None), None);
        // Gone since: the name Siri has with it is looked for instead.
        let gone = SiriAsk { key: Some("album:999".into()), ..ask("Currents", SiriKind::Album) };
        assert_eq!(played(&db, &gone).context, context(ContextKind::Album, "21"));
    }

    #[tokio::test]
    async fn siri_is_told_the_playlists_mixes_and_artists() {
        let (db, _d) = library().await;
        let v = db.read(vocabulary).unwrap();
        assert_eq!(v.playlists, ["Road Trip", "Daily Mix 1", "Daily Mix 2", "Hip-Hop Mix", "Chill Mix"]);
        assert_eq!(v.artists.len(), 2);
    }
}
