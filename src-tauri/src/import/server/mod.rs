//! The connected streaming account, kept in step by the user's server.
//!
//! A Platter Bridge is always on, so with one linked the account doesn't
//! wait for a computer to be open:
//! - The device that signed in hands the sign-in over ([`Handover`], sealed
//!   on the link like the Lidarr key), with what bringing music over already
//!   sent to the server, so nothing is made a second time. It drops its own
//!   copy once the Bridge says it has it: one holder at a time, because a
//!   refresh can replace the token ([`device`]).
//! - The Bridge reads the account, matches it against its own copy of the
//!   library, likes songs and makes playlists with its own Plex sign-in,
//!   and asks its Lidarr for albums ([`host`]). It has to be signed in as
//!   the same Plex user on the same server, or it refuses.
//! - Every device asks the Bridge for the page and passes on what the user
//!   presses there. New follows go into the shared Lidarr state, where the
//!   first device to see them adds them to the synced follow list and marks
//!   them taken, so an unfollow stays.
//!
//! Without a Bridge, or with an older one, the computer that signed in goes
//! on doing it.

pub mod device;
pub mod host;
#[cfg(test)]
pub(crate) mod tests;

use std::collections::BTreeMap;

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use super::account::follows::Known;
use super::account::{SOURCE, State};
use super::bring::Ask;
use crate::db::store::{kv_get, kv_set};
use crate::error::{AppError, AppResult};
use crate::settings::{ExplicitContent, LikedMeans, Settings};
use crate::social::follows::FollowedArtist;

/// Set on a device while a Bridge keeps the account in step: the account's
/// music is left to it here.
pub const AWAY_KEY: &str = "bring.away";
/// Set in the shared Lidarr state once the account was brought over from any
/// device: another one signing in doesn't do it by itself, as what the user
/// took off in Platter since is only known where it was sent from.
pub const BROUGHT_KEY: &str = "importBrought";
/// Set on a device when the user signs in to bring the account over (unix
/// ms), until its music does: at the first read that works, or by the Bridge.
pub const COMES_KEY: &str = "import.device.comesOver";
/// Follows the Bridge found, in the shared Lidarr state.
pub const FOLLOW_PREFIX: &str = "importFollow:";
/// A handover the Bridge gets later than this is refused, so a device that
/// went on by itself isn't surprised hours later.
pub const GOOD_FOR_MS: i64 = 10 * 60 * 1000;

/// What the user set, for the Bridge to follow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Prefs {
    pub keep: bool,
    pub liked: bool,
    pub playlists: bool,
    pub albums: bool,
    pub follows: bool,
    pub remove: bool,
    pub like_arrivals: bool,
    pub fill_playlists: bool,
    pub get_new: bool,
    pub explicit: ExplicitContent,
    /// Which stars are a like already.
    pub liked_means: LikedMeans,
    pub per_day: u32,
    pub min_free_gb: u32,
    pub max_queue: u32,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs::of(&Settings::default())
    }
}

impl Prefs {
    pub fn of(s: &Settings) -> Self {
        Prefs {
            keep: s.streaming_recheck,
            liked: s.streaming_liked,
            playlists: s.streaming_playlists,
            albums: s.streaming_albums,
            follows: s.streaming_follows,
            remove: s.streaming_remove,
            like_arrivals: s.bring_like_arrivals,
            fill_playlists: s.bring_fill_playlists,
            get_new: s.bring_get_new,
            explicit: s.explicit_content,
            liked_means: s.liked_means,
            per_day: s.bring_in_per_day,
            min_free_gb: s.bring_in_min_free_gb,
            max_queue: s.bring_in_max_queue,
        }
    }

    pub fn put(&self, s: &mut Settings) {
        s.streaming_recheck = self.keep;
        s.streaming_liked = self.liked;
        s.streaming_playlists = self.playlists;
        s.streaming_albums = self.albums;
        s.streaming_follows = self.follows;
        s.streaming_remove = self.remove;
        s.bring_like_arrivals = self.like_arrivals;
        s.bring_fill_playlists = self.fill_playlists;
        s.bring_get_new = self.get_new;
        s.explicit_content = self.explicit;
        s.liked_means = self.liked_means;
        s.bring_in_per_day = self.per_day.clamp(1, crate::lidarr::waves::MAX_PER_DAY);
        s.bring_in_min_free_gb = self.min_free_gb.min(100_000);
        s.bring_in_max_queue = self.max_queue.clamp(1, 1_000);
    }
}

/// The settings here, and when they last changed on this device (unix ms, 0
/// before the first change). Every device sends its own, and the newest
/// change is the one the Bridge follows.
pub fn prefs_now(c: &Connection, s: &Settings, now_ms: i64) -> AppResult<(Prefs, i64)> {
    const KEY: &str = "import.device.prefs";
    let now = Prefs::of(s);
    let was: Option<(Prefs, i64)> = kv_get(c, KEY)?.and_then(|v| serde_json::from_str(&v).ok());
    let next = match was {
        Some((p, at)) if p == now => return Ok((now, at)),
        Some(_) => (now, now_ms),
        None => (now, 0),
    };
    kv_set(c, KEY, &json(&next)?)?;
    Ok(next)
}

/// The sign-in and everything the Bridge needs to carry on from it.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Handover {
    /// Made for this handover; the same one again is only confirmed again.
    pub id: String,
    /// Unix ms.
    pub good_until: i64,
    /// When the user signed in (unix ms, 0 from before that was kept). The
    /// newest sign-in is the one that stays.
    pub signed_in_at: i64,
    pub client_id: String,
    pub refresh: String,
    /// The Plex user and server this device uses.
    pub plex_user: String,
    pub plex_server: String,
    pub prefs: Prefs,
    /// When they were last changed there ([`prefs_now`]).
    #[serde(default)]
    pub prefs_at: i64,
    pub kept: Kept,
}

impl std::fmt::Debug for Handover {
    // Never prints the sign-in.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Handover").field("id", &self.id).finish_non_exhaustive()
    }
}

/// What bringing the account over did already.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Kept {
    /// The user brought the account over: its music goes to the server.
    pub brought: bool,
    pub lists: Vec<KeptList>,
    /// Songs sent, by target.
    pub sent: BTreeMap<String, KeptSongs>,
    /// The artists the account follows, and what came of each.
    pub follows: Known,
    /// Get was pressed for every album: new ones are got by themselves.
    pub got_all: bool,
    /// Albums the user asked for or took off: key, artist, album, state.
    pub albums: Vec<(String, String, String, String)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeptList {
    pub target: String,
    pub name: String,
    pub playlist_id: Option<String>,
    #[serde(default)]
    pub gone: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KeptSongs {
    /// The ones this put there itself.
    pub ours: Vec<String>,
    pub others: Vec<String>,
}

/// What a device asks of the Bridge about the account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Request {
    /// Take the sign-in over.
    Take { handover: Box<Handover> },
    /// The page.
    View,
    /// Bring the account over: its likes and playlists go to the server.
    Adopt,
    Get { ask: Ask },
    /// Songs that left one of the account's lists: take them off, or keep them.
    Settle { target: String, remove: bool },
    /// Read the account now.
    Read,
    /// Stop reading.
    Stop,
    SignOut,
    /// A playlist's songs that aren't in the library yet.
    Waiting { playlist_id: String },
    /// Something from a newer build.
    #[serde(other)]
    Unknown,
}

/// The account in the Bridge's status, small enough to go with each one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Line {
    /// The last handover it took.
    pub taken: String,
    /// The sign-in stopped working: the user signs in again.
    pub expired: bool,
    /// Unix ms of the last read that finished.
    pub last_read: Option<i64>,
    /// Songs wait for a yes before they're taken off a list.
    pub asks: bool,
}

/// A follow the Bridge found, waiting for a device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FoundFollow {
    pub artist: FollowedArtist,
    #[serde(default)]
    pub taken: bool,
}

fn json<T: Serialize>(v: &T) -> AppResult<String> {
    serde_json::to_string(v).map_err(|e| AppError::Internal(e.to_string()))
}

fn kv_json<T: serde::de::DeserializeOwned + Default>(c: &Connection, key: &str) -> AppResult<T> {
    Ok(kv_get(c, key)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default())
}

/// The account's targets: its liked list and its playlists.
fn ours(target: &str) -> bool {
    target == super::bring::liked_target(SOURCE) || target.starts_with(&super::bring::list_target(SOURCE, ""))
}

/// The account's target for one of the same service's data download, so what
/// was sent for that isn't sent again.
fn from_download(target: &str) -> Option<String> {
    use super::bring::{DOWNLOAD, liked_target, list_target};
    if target == liked_target(DOWNLOAD) {
        return Some(liked_target(SOURCE));
    }
    target.strip_prefix(&list_target(DOWNLOAD, "")).map(|k| list_target(SOURCE, k))
}

/// What was done here for the account, to hand over. `None` while something
/// is still on its way to the server: a playlist not made there yet would be
/// made a second time.
pub fn kept(c: &Connection) -> AppResult<Option<Kept>> {
    let waiting: bool = c.query_row("SELECT EXISTS (SELECT 1 FROM playlist_ops)", [], |r| r.get(0))?;
    if waiting {
        return Ok(None);
    }
    let mut out = Kept { follows: kv_json(c, super::account::follows::KNOWN_KEY)?, got_all: super::bring::gets_new(c, SOURCE)?, ..Default::default() };
    // Also while a handover is under way, when it doesn't count here.
    out.brought = super::bring::is_brought(c, SOURCE)? || kv_get(c, COMES_KEY)?.is_some();
    // The account's own first ("pl:streaming-account:" sorts before
    // "pl:streaming:"), then the download's it doesn't have.
    let mut st = c.prepare("SELECT target, name, playlist_id, gone FROM import_bring_lists ORDER BY target")?;
    for l in st.query_map([], |r| Ok(KeptList { target: r.get(0)?, name: r.get(1)?, playlist_id: r.get(2)?, gone: r.get(3)? }))? {
        let mut l = l?;
        if let Some(t) = from_download(&l.target).filter(|t| out.lists.iter().all(|x| x.target != *t)) {
            l.target = t;
        }
        if ours(&l.target) {
            l.playlist_id = l.playlist_id.map(|p| crate::db::playlists::resolve_id(c, &p)).transpose()?;
            out.lists.push(l);
        }
    }
    let mut st = c.prepare("SELECT target, track_id, ours FROM import_bring_applied ORDER BY target, track_id")?;
    for r in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, bool>(2)?)))? {
        let (target, id, mine) = r?;
        let target = from_download(&target).unwrap_or(target);
        if ours(&target) {
            let s = out.sent.entry(target).or_default();
            if mine { s.ours.push(id) } else { s.others.push(id) }
        }
    }
    out.albums = super::bring::album_choices(c)?;
    Ok(Some(out))
}

/// On the Bridge: what a device did joins what's kept here.
pub fn take_kept(c: &Connection, k: &Kept) -> AppResult<()> {
    for l in k.lists.iter().filter(|l| ours(&l.target)) {
        c.execute(
            "INSERT INTO import_bring_lists (target, name, playlist_id, gone) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (target) DO UPDATE SET gone = max(gone, excluded.gone), playlist_id = coalesce(playlist_id, excluded.playlist_id)",
            params![l.target, l.name, l.playlist_id, l.gone],
        )?;
    }
    let mut ins = c.prepare(
        "INSERT INTO import_bring_applied (target, track_id, ours) VALUES (?1, ?2, ?3)
         ON CONFLICT (target, track_id) DO UPDATE SET ours = max(ours, excluded.ours)",
    )?;
    for (target, s) in k.sent.iter().filter(|(t, _)| ours(t)) {
        for (ids, mine) in [(&s.ours, true), (&s.others, false)] {
            for id in ids {
                ins.execute(params![target, id, mine])?;
            }
        }
    }
    // Followed once on any device is followed once.
    let mut known: Known = kv_json(c, super::account::follows::KNOWN_KEY)?;
    for (id, one) in &k.follows {
        let mine = known.entry(id.clone()).or_insert_with(|| one.clone());
        mine.followed |= one.followed;
    }
    kv_set(c, super::account::follows::KNOWN_KEY, &json(&known)?)?;
    super::bring::take_album_choices(c, &k.albums, now_ms())?;
    if k.got_all {
        super::bring::note_got_all(c, &[SOURCE.to_string()])?;
    }
    Ok(())
}

fn now_ms() -> i64 {
    crate::db::queries::now_s() * 1000
}

/// Whether a state means the user has to sign in again.
fn expired(s: State) -> bool {
    matches!(s, State::Expired | State::Refused | State::SignedOut)
}
