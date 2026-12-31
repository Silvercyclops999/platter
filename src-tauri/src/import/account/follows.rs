//! Artists followed in the connected account become follows in Platter.
//!
//! An artist is only taken when it's certain who they are: MusicBrainz
//! links the service's own page for them, or a song of theirs in the
//! user's likes or playlists is in the library under that name. A name
//! alone is never enough (plenty of artists share one); those are listed
//! by name instead. Each artist is followed once, so unfollowing them in
//! Platter sticks.

use std::collections::{BTreeMap, HashMap, HashSet};

use async_trait::async_trait;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::artistinfo::Fetch;
use crate::db::popular::credit_id;
use crate::error::AppResult;
use crate::identity::fold::fold_artist;
use crate::social::follows::FollowedArtist;

/// Where [`Known`] is kept.
pub const KNOWN_KEY: &str = "import.account.follows";
/// Most artists looked up on MusicBrainz in one read (about one a second).
pub const LOOKUPS: usize = 100;
/// An artist MusicBrainz didn't know is looked up again after this long.
pub const AGAIN_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// What following needs from the rest of the app.
#[async_trait]
pub trait Follower: Send + Sync {
    /// The MusicBrainz artist linked to a page of the service.
    async fn artist_by_page(&self, page: &str) -> Fetch<String>;
    /// A library artist's MusicBrainz id, when it's known.
    async fn library_mbid(&self, artist_id: &str, name: &str) -> Option<String>;
    /// Follow them, unless they are already. False when the place is taken
    /// by another artist of the same name.
    fn follow(&self, artist: FollowedArtist) -> AppResult<bool>;
    /// The artists the user keeps out of Lidarr. Following one would ask
    /// Lidarr for their new albums, so they aren't followed from here.
    async fn left_out(&self) -> AppResult<LeftOut>;
}

/// Artists on Lidarr's exclusion list.
#[derive(Debug, Clone, Default)]
pub struct LeftOut {
    pub mbids: HashSet<String>,
    /// Folded names, for an artist whose MusicBrainz id isn't known.
    pub names: HashSet<String>,
}

impl LeftOut {
    pub fn add(&mut self, mbid: &str, name: &str) {
        self.mbids.insert(mbid.trim().to_ascii_lowercase());
        self.names.insert(fold_artist(name));
    }

    pub fn has(&self, name: &str, mbid: Option<&str>) -> bool {
        match mbid {
            Some(m) => self.mbids.contains(&m.to_ascii_lowercase()),
            None => self.names.contains(&fold_artist(name)),
        }
    }
}

/// The app's: MusicBrainz through the artist info service, follows through
/// the social one.
pub struct AppFollower {
    pub info: crate::artistinfo::ArtistInfoService,
    pub social: crate::social::Social,
    pub lidarr: crate::lidarr::Lidarr,
}

#[async_trait]
impl Follower for AppFollower {
    async fn artist_by_page(&self, page: &str) -> Fetch<String> {
        if !self.info.usable(crate::artistinfo::InfoSource::Musicbrainz) {
            return Err(crate::artistinfo::FetchError::Unavailable("MusicBrainz is switched off".into()));
        }
        let (http, limiter) = (self.info.http(), self.info.musicbrainz_limiter());
        crate::artistinfo::musicbrainz::MusicBrainz { http: http.as_ref(), limiter: &limiter }.artist_by_page(page).await
    }

    async fn library_mbid(&self, artist_id: &str, name: &str) -> Option<String> {
        self.info.artist_mbid(artist_id, name).await
    }

    fn follow(&self, artist: FollowedArtist) -> AppResult<bool> {
        self.social.follow_sure(artist)
    }

    async fn left_out(&self) -> AppResult<LeftOut> {
        let mut out = LeftOut::default();
        for e in crate::import::bring::blocked(&self.lidarr).await? {
            out.add(&e.foreign_id, &e.artist_name);
        }
        Ok(out)
    }
}

/// An artist as the account names them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artist {
    pub id: String,
    pub name: String,
    /// Their page on the service.
    pub page: Option<String>,
}

pub fn artist_of(v: &Value) -> Option<Artist> {
    let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let id = text(v.get("id"))?;
    let end = format!("/artist/{id}");
    let page = v
        .get("external_urls")
        .and_then(Value::as_object)
        .and_then(|o| o.values().filter_map(Value::as_str).find(|u| u.starts_with("https://") && u.ends_with(&end)).map(str::to_string));
    Some(Artist { name: text(v.get("name"))?, id, page })
}

/// What came of one followed artist.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct One {
    pub name: String,
    pub followed: bool,
    /// Kept out of Lidarr by the user, so not followed.
    pub left_out: bool,
    /// Not followed in the account at the last read.
    pub away: bool,
    /// Unix ms of the last MusicBrainz answer.
    pub looked_at: Option<i64>,
}

/// Every artist the account follows, by the service's id.
pub type Known = BTreeMap<String, One>;

/// The followed count and the names that couldn't be matched.
pub fn summary(known: &Known) -> (u64, Vec<String>) {
    let mut left: Vec<String> = known.values().filter(|o| !o.followed && !o.left_out && !o.away && o.looked_at.is_some()).map(|o| o.name.clone()).collect();
    left.sort_by_key(|n| n.to_lowercase());
    (known.values().filter(|o| o.followed && !o.away).count() as u64, left)
}

/// The library artist a song of theirs proves: the song was matched, and
/// the artist it's under has their name.
pub fn proven(c: &Connection, source: &str, name: &str, songs: &[String]) -> AppResult<Option<String>> {
    let want = fold_artist(name);
    let mut st = c.prepare_cached(
        "SELECT a.id, a.title FROM import_songs s JOIN tracks t ON t.id = s.track_id JOIN artists a ON a.id = t.artist_id
         WHERE s.source = ?1 AND s.song_key = ?2 AND s.status = 'matched'",
    )?;
    for k in songs {
        let hit: Option<(String, String)> = st.query_row(params![source, k], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        if let Some((id, title)) = hit
            && !want.is_empty()
            && fold_artist(&title) == want
        {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

/// The one library artist with this name (None when there are two).
pub fn named(c: &Connection, name: &str) -> AppResult<Option<String>> {
    let want = fold_artist(name);
    let mut st = c.prepare_cached("SELECT id, title FROM artists")?;
    let mut hits = Vec::new();
    for r in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (id, title) = r?;
        if !want.is_empty() && fold_artist(&title) == want {
            hits.push(id);
        }
    }
    // One artist under two names is one artist.
    for h in &mut hits {
        *h = crate::db::merge::shown_as(c, h)?;
    }
    hits.sort();
    hits.dedup();
    Ok(if hits.len() == 1 { hits.pop() } else { None })
}

/// The follow for an artist MusicBrainz is sure of: the library's artist,
/// unless that's known to be someone else of the same name.
pub async fn sure(f: &dyn Follower, a: &Artist, mbid: String, proven: Option<String>, named: Option<String>, now_s: i64) -> FollowedArtist {
    let id = match proven.or(named) {
        Some(id) => match f.library_mbid(&id, &a.name).await {
            Some(m) if !m.eq_ignore_ascii_case(&mbid) => credit_id(&a.name),
            _ => id,
        },
        None => credit_id(&a.name),
    };
    FollowedArtist { id, title: a.name.clone(), thumb: None, followed_at: now_s, just_show: false, mbid: Some(mbid.to_ascii_lowercase()) }
}

/// The songs each artist (by the service's id) has in these items.
pub fn songs_by(items: &[Value], out: &mut HashMap<String, Vec<String>>) {
    for it in items {
        let Some(t) = it.get("item").filter(|v| !v.is_null()).or_else(|| it.get("track").filter(|v| !v.is_null())) else { continue };
        let first = t.pointer("/artists/0/id").and_then(Value::as_str).filter(|s| !s.is_empty());
        if let (Some(id), Some(s)) = (first, super::song_of(t)) {
            out.entry(id.to_string()).or_default().push(crate::import::matching::song_key(&s));
        }
    }
}
