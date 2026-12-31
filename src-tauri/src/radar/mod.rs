//! Release radar: new official albums, EPs and singles from followed
//! artists and the artists played most, looked up on MusicBrainz about once
//! a day, and new albums by followed artists got through Lidarr.
//!
//! The look is light: artists' MusicBrainz ids come from the artist info
//! cache, and their recent release groups are asked for a few artists at a
//! time in one search, through the shared one-a-second MusicBrainz limiter,
//! with answers cached for most of a day. Every release group shown passes
//! the same rules a request does (an official release, album, EP or single,
//! credited to the artist alone, no compilation or live album).
//!
//! What was found lives on this device. Whether each release is in the
//! library, can be requested or was requested is worked out when the page
//! is read. An artist's first look only sets the scene: nothing found then
//! is announced or requested automatically.
//!
//! Following an artist gets their new albums, EPs and singles (and ones they
//! lead with a guest), unless the follow is set to just show them. That runs
//! with the Release radar shelf off too: then only followed artists are
//! looked at. Found releases and follows are matched by MusicBrainz id, so
//! an artist known by two names is one artist. Only releases found
//! after the follow are asked for, at most the daily cap a day, and each goes
//! through Lidarr's full request path: the owner check, the MusicBrainz
//! guards (title clash with anything in the library, unreleased ones
//! included, bootleg or promo only) and the whole setup check. Refusals stay
//! in the Requests list with why. Only one of the user's devices asks for a
//! release: each claims it first (`lidarr::shared`) and asks on a later pass
//! once its claim has settled and still wins. Artists an older build had
//! auto-request on for become followed ones.

pub mod bridge;
pub mod commands;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use crate::artistinfo::is_mbid;
use crate::db::DbHandle;
use crate::db::store::{kv_get, kv_set};
use crate::error::{AppError, AppResult};
use crate::identity::fold::fold_artist;
use crate::lidarr::ArtistMbid;
use crate::lidarr::mbpick::{self, Group, MbGet, Refusal, Want, clash, library_albums};
use crate::lidarr::request::{RequestInput, RequestRecord, cover_thumb};
use crate::lidarr::shared::ClaimState;
use crate::lidarr::status::RequestState;
use crate::plex::state::EventSink;
use crate::social::Notifier;
use crate::social::follows::{FollowStore, FollowedArtist};

pub const EVENT_CHANGED: &str = "radar://changed";

const DAY: i64 = 24 * 3600;
/// Releases from the last this many days (and any announced for later).
pub const WINDOW_DAYS: i64 = 90;
/// Releases out up to this many days before a follow (or since it, while
/// nothing could be got) are got too, within the window.
pub const REACH_BACK_DAYS: i64 = 60;
/// A new look once this long has passed since the last ("about daily").
pub const CHECK_EVERY: i64 = 20 * 3600;
/// How long a MusicBrainz answer is kept for the radar.
pub const MB_TTL: i64 = 18 * 3600;
/// After a look that failed (offline, MusicBrainz busy), the next try waits this long.
const RETRY_AFTER: i64 = 3600;
/// Most artists looked at, unless more are followed.
pub const MAX_ARTISTS: usize = 60;
/// Most followed artists looked at (about a minute of MusicBrainz per 60).
pub const MAX_FOLLOWED: usize = 500;
/// Artists played most (last 90 days) added to the followed ones.
pub const TOP_ARTISTS: usize = 10;
/// Artists per MusicBrainz search.
pub const BATCH: usize = 8;
/// Pages of one search read at most (100 each).
const MAX_PAGES: usize = 2;
/// Most releases kept.
pub const MAX_ITEMS: usize = 80;
/// Daily cap choices for new albums got.
pub const CAP_CHOICES: [u32; 5] = [1, 2, 3, 5, 10];
pub const DEFAULT_CAP: u32 = 3;

const STORE_KEY: &str = "radar.state.v1";
/// Most MusicBrainz ids looked up for one Bridge plan.
const PLAN_LOOKUPS: usize = 5;
/// Where an older build kept the artists it auto-requested for.
pub const LEGACY_AUTO_KEY: &str = "radar.auto.v1";

// ---------------------------------------------------------------- stored

/// A release the radar found (kept on this device).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Found {
    pub release_group_id: String,
    pub title: String,
    /// The artist as the library (or the follow) names them.
    pub artist: String,
    #[serde(default)]
    pub artist_id: Option<String>,
    pub artist_mbid: String,
    /// `album`, `ep` or `single`.
    pub kind: String,
    /// The first release date (`YYYY-MM-DD`, `YYYY-MM` or `YYYY`).
    pub date: String,
    pub found_at: i64,
    /// Found on the artist's first look: shown, never announced, and got
    /// only when it comes out after the follow.
    #[serde(default)]
    pub baseline: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Stored {
    checked_at: Option<i64>,
    /// When the last look was tried (it may have failed).
    tried_at: Option<i64>,
    items: Vec<Found>,
    /// Artists (MusicBrainz ids) looked at before.
    known: Vec<String>,
    /// Release groups asked for for followed artists, or passed over
    /// (whatever came of it).
    auto_tried: Vec<String>,
    /// What was being got at the last pass, so a change (an artist set
    /// back to get, singles turned on, a first run after an update) only
    /// gets what comes out from then on.
    getting: Option<Getting>,
    /// Artists' MusicBrainz ids from the last look, by folded name, for
    /// the plan a Bridge gets (`bridge`).
    mbids: BTreeMap<String, String>,
    /// A look has run that keeps releases an artist leads with others.
    /// Before it, those were left out, so the first look that keeps them
    /// takes the ones it finds as already there, not as new.
    leads: bool,
    /// Recent releases passed over by an older build were let through once.
    reached_back: bool,
}

/// What new albums are got for: the settings and artists at one pass.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Getting {
    at: i64,
    get: bool,
    singles: bool,
    /// Followed artists (folded names) not set to just show.
    artists: Vec<String>,
    /// Their MusicBrainz ids, as far as they're known, so an artist found
    /// under another name ("Ye" for "Kanye West") is still theirs.
    mbids: Vec<String>,
}

impl Getting {
    fn takes(&self, f: &Found) -> bool {
        let kind = f.kind == "album" || f.kind == "ep" || (f.kind == "single" && self.singles);
        let theirs = self.artists.contains(&fold_artist(&f.artist)) || self.mbids.iter().any(|m| m.eq_ignore_ascii_case(&f.artist_mbid));
        self.get && kind && theirs
    }
}

impl Found {
    /// Whether it comes out after the day of `at` (known to the day only).
    fn out_after(&self, at: i64) -> bool {
        self.date.len() == 10 && self.date > ymd(at)
    }
}

/// An artist an older build had auto-request on for (this device).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyAuto {
    id: String,
    name: String,
    enabled_at: i64,
}

// ---------------------------------------------------------------- what the UI reads

/// One release on the radar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RadarItem {
    pub release_group_id: String,
    pub title: String,
    pub artist: String,
    pub artist_id: Option<String>,
    pub kind: String,
    pub date: String,
    /// The Cover Art Archive's front cover, through the art cache.
    pub thumb: Option<String>,
    /// The library album it matches ("In your library").
    pub library_album_id: Option<String>,
    /// A request made for it.
    pub request: Option<RequestState>,
    /// The request was made because the artist is followed.
    pub auto: bool,
    /// Why it can't be requested (it shares a title with an unreleased album).
    pub refusal: Option<String>,
    /// Found since the last look before this one.
    pub new: bool,
}

/// `release_radar`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RadarPage {
    /// The setting is on.
    pub shown: bool,
    pub items: Vec<RadarItem>,
    pub checked_at: Option<i64>,
    /// A look is going now.
    pub checking: bool,
    /// Request buttons show.
    pub lidarr_ready: bool,
    /// Artists looked at: followed ones and those played most.
    pub artists: u32,
}

// ---------------------------------------------------------------- what the radar needs

/// An artist to look at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RadarArtist {
    pub id: Option<String>,
    pub name: String,
}

/// The artists played most lately.
pub trait TopPlayed: Send + Sync {
    fn top(&self, limit: usize) -> Vec<RadarArtist>;
}

/// The stats tables' top artists over the last 90 days.
pub struct StatsTop(pub DbHandle);

impl TopPlayed for StatsTop {
    fn top(&self, limit: usize) -> Vec<RadarArtist> {
        self.0
            .read(|c| {
                let today = crate::stats::today(c)?;
                let d = crate::stats::Days { lo: today - WINDOW_DAYS, hi: today, all: false };
                crate::stats::top_artists(c, d, limit as u32)
            })
            .unwrap_or_default()
            .into_iter()
            .map(|a| RadarArtist { id: a.artist_id, name: a.name })
            .collect()
    }
}

/// Lidarr, as the radar uses it.
#[async_trait]
pub trait RadarLidarr: Send + Sync {
    /// Set up and the last setup check passed.
    fn ready(&self) -> bool;
    fn requests(&self) -> Vec<RequestRecord>;
    async fn request_auto(&self, input: RequestInput) -> AppResult<RequestRecord>;
    /// Claim getting a release among the user's devices, so only one asks.
    fn claim(&self, event: &str) -> AppResult<ClaimState>;
    /// New albums asked for on `day` (unix days) by all of the user's
    /// devices and Bridges, as far as this one knows.
    fn asked_on(&self, _day: i64) -> usize {
        0
    }
    /// One more asked for on `day` by this one.
    fn note_asked(&self, _day: i64) {}
    /// Asked for before by this one (on the list, or left it) and didn't fail.
    fn asked_before(&self, _rgid: &str) -> bool {
        false
    }
    /// Some device or Bridge has claimed `event` (it asked, or is about to).
    fn claimed(&self, _event: &str) -> bool {
        false
    }
    /// Why it isn't ready, in a few plain words.
    fn not_ready_why(&self) -> String {
        "Lidarr isn't ready yet, so nothing new comes in.".into()
    }
}

/// New albums got for follows on one day, one count per device (each
/// writes only its own, so none is lost when two ask at once), shared
/// among the user's devices.
const FOLLOW_DAY_PREFIX: &str = "follow:day|";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
struct FollowDay {
    day: i64,
    n: usize,
}

#[async_trait]
impl RadarLidarr for crate::lidarr::Lidarr {
    fn ready(&self) -> bool {
        self.status().ready
    }
    fn requests(&self) -> Vec<RequestRecord> {
        crate::lidarr::Lidarr::requests(self)
    }
    async fn request_auto(&self, input: RequestInput) -> AppResult<RequestRecord> {
        crate::lidarr::Lidarr::request_auto(self, input).await
    }
    fn asked_before(&self, rgid: &str) -> bool {
        crate::lidarr::Lidarr::asked_before(self, rgid)
    }
    fn claimed(&self, event: &str) -> bool {
        self.shared().holder(event).is_some()
    }
    fn claim(&self, event: &str) -> AppResult<ClaimState> {
        crate::lidarr::Lidarr::claim(self, event)
    }
    fn asked_on(&self, day: i64) -> usize {
        self.shared().list::<FollowDay>(FOLLOW_DAY_PREFIX).into_iter().filter(|(_, d)| d.day == day).map(|(_, d)| d.n).sum()
    }
    fn not_ready_why(&self) -> String {
        let st = self.status();
        match () {
            _ if st.not_owner => "Only the server's owner gets new music through Lidarr.".into(),
            _ if st.home_quiet => "Platter at home isn't answering, so new music waits until it does.".into(),
            _ if st.check_failed => "Lidarr's setup check found a problem, so nothing new comes in. Settings, Lidarr, says what.".into(),
            _ if !st.home_side && !(st.url_set || st.away_set) => "Lidarr isn't set up, so new music can't come in by itself.".into(),
            _ => "Lidarr isn't ready yet, so nothing new comes in.".into(),
        }
    }
    fn note_asked(&self, day: i64) {
        let key = format!("{FOLLOW_DAY_PREFIX}{}", self.shared().device());
        let n = self.shared().get::<FollowDay>(&key).filter(|d| d.day == day).map_or(0, |d| d.n);
        if let Err(e) = self.shared().put(&key, &FollowDay { day, n: n + 1 }) {
            tracing::debug!("release radar: day count: {e}");
        }
    }
}

pub struct RadarDeps {
    pub db: DbHandle,
    /// MusicBrainz, paced and cached for most of a day.
    pub mb: Arc<dyn MbGet>,
    pub mbids: Arc<dyn ArtistMbid>,
    pub follows: Arc<dyn FollowStore>,
    pub top: Arc<dyn TopPlayed>,
    pub lidarr: Arc<dyn RadarLidarr>,
    pub notifier: Arc<dyn Notifier>,
    pub events: Arc<dyn EventSink>,
    /// MusicBrainz may be asked (its source is on and the app is online).
    pub usable: Arc<dyn Fn() -> bool + Send + Sync>,
    pub private_session: Arc<AtomicBool>,
    pub clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

/// Whether a followed artist's new music comes in, in words (the
/// Following sheet and the artist page).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FollowStatus {
    pub followed: bool,
    /// Their new music comes in by itself.
    pub getting: bool,
    pub line: String,
}

/// `YYYY-MM-DD` (or `YYYY-MM`, `YYYY`) as "March 28, 2026".
fn plain_date(d: &str) -> String {
    const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    let mut parts = d.split('-');
    let (y, m, day) = (parts.next().unwrap_or_default(), parts.next().and_then(|m| m.parse::<usize>().ok()), parts.next().and_then(|d| d.parse::<u32>().ok()));
    match (m.and_then(|m| MONTHS.get(m.wrapping_sub(1))), day) {
        (Some(m), Some(day)) => format!("{m} {day}, {y}"),
        (Some(m), None) => format!("{m} {y}"),
        _ => y.to_string(),
    }
}

/// What a look found and did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Outcome {
    /// Releases new since the last look (not an artist's first look).
    pub new: Vec<Found>,
    /// Requests made for followed artists, refused ones included.
    pub auto: Vec<RequestRecord>,
    /// New albums left for another day by the daily cap.
    pub waiting: usize,
}

#[derive(Clone)]
pub struct Radar {
    inner: Arc<RadarDeps>,
    checking: Arc<AtomicBool>,
    one: Arc<tokio::sync::Mutex<()>>,
    /// Followed artists whose MusicBrainz id wasn't found for the Bridge's
    /// plan, and when (this run only), so they're tried again a day later.
    missed: Arc<parking_lot::Mutex<HashMap<String, i64>>>,
}

// ---------------------------------------------------------------- MusicBrainz

/// `YYYY-MM-DD` for a unix time.
pub fn ymd(unix: i64) -> String {
    let (y, m, d) = crate::stats::civil_from_days(unix.div_euclid(DAY));
    format!("{y:04}-{m:02}-{d:02}")
}

/// One search for the release groups of several artists that first came
/// out on or after `from`.
pub fn search_url(mbids: &[String], from: &str, offset: usize) -> String {
    let arids: Vec<String> = mbids.iter().map(|m| format!("arid:{m}")).collect();
    let mut u = Url::parse(&format!("{}/release-group", mbpick::WS)).expect("static url");
    u.query_pairs_mut()
        .append_pair("query", &format!("({}) AND firstreleasedate:[{from} TO 9999]", arids.join(" OR ")))
        .append_pair("limit", "100")
        .append_pair("offset", &offset.to_string())
        .append_pair("fmt", "json");
    u.into()
}

/// The release groups in a search answer, read like a lookup (statuses
/// from their releases, credit from the group).
pub fn parse_search(v: &Value) -> Vec<Group> {
    v.get("release-groups").and_then(Value::as_array).map(|a| a.iter().filter_map(mbpick::parse_group).collect()).unwrap_or_default()
}

/// Whether a group belongs on the radar for this artist: every request
/// rule for a followed artist's release but the title clash (shown
/// separately), and a known date.
pub fn fits(g: &Group, want: &Want) -> bool {
    !g.first_release.trim().is_empty() && mbpick::vet_lead(g, want, &[]).is_ok()
}

// ---------------------------------------------------------------- texts

fn kind_word(kind: &str) -> &'static str {
    match kind {
        "ep" => "EP",
        "single" => "single",
        _ => "album",
    }
}

/// The notification for new releases: (title, body).
pub fn notice(found: &[Found]) -> Option<(String, String)> {
    match found {
        [] => None,
        [f] => Some((format!("New {} from {}", kind_word(&f.kind), f.artist), f.title.clone())),
        [f, rest @ ..] => {
            let artists: HashSet<String> = found.iter().map(|f| fold_artist(&f.artist)).collect();
            if artists.len() == 1 {
                Some((format!("New from {}", f.artist), format!("{} and {} more", f.title, rest.len())))
            } else {
                Some(("Release radar".into(), format!("{} new releases from artists you follow and play", found.len())))
            }
        }
    }
}

/// The summary after new albums were asked for: (title, body).
pub fn summary(made: &[RequestRecord], waiting: usize, cap: u32) -> Option<(String, String)> {
    let sent: Vec<&RequestRecord> = made.iter().filter(|r| r.state != RequestState::Failed).collect();
    let refused = made.len() - sent.len();
    if made.is_empty() && waiting == 0 {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    match sent.as_slice() {
        [] => {}
        [r] => parts.push(format!("Getting {} by {}.", r.title, r.artist)),
        many => parts.push(format!(
            "Getting {} new releases: {}.",
            many.len(),
            many.iter().map(|r| r.title.as_str()).collect::<Vec<_>>().join(", ")
        )),
    }
    match refused {
        0 => {}
        1 => parts.push("1 couldn't be asked for. Requests in Settings say why.".into()),
        n => parts.push(format!("{n} couldn't be asked for. Requests in Settings say why.")),
    }
    match waiting {
        0 => {}
        1 => parts.push(format!("1 more waits for tomorrow (up to {cap} a day).")),
        n => parts.push(format!("{n} more wait for tomorrow (up to {cap} a day).")),
    }
    Some(("New from artists you follow".into(), parts.join(" ")))
}

/// A followed artist's MusicBrainz id: their own, else the one the last
/// look found for their name.
fn follow_mbid(f: &FollowedArtist, found: &BTreeMap<String, String>) -> Option<String> {
    f.mbid.clone().or_else(|| found.get(&fold_artist(&f.title)).cloned()).map(|m| m.to_ascii_lowercase()).filter(|m| is_mbid(m))
}

/// The follows a found release belongs to: by MusicBrainz id first (the
/// same artist under another name, "Ye" and "Kanye West"), then by name.
struct FollowsOf<'a> {
    by_id: HashMap<String, &'a FollowedArtist>,
    by_name: HashMap<String, &'a FollowedArtist>,
}

impl<'a> FollowsOf<'a> {
    fn new(follows: &'a [FollowedArtist], mbids: &BTreeMap<String, String>) -> Self {
        Self {
            by_id: follows.iter().filter_map(|f| Some((follow_mbid(f, mbids)?, f))).collect(),
            by_name: follows.iter().map(|f| (fold_artist(&f.title), f)).collect(),
        }
    }

    fn of(&self, f: &Found) -> Option<&'a FollowedArtist> {
        self.by_id.get(&f.artist_mbid.to_ascii_lowercase()).or_else(|| self.by_name.get(&fold_artist(&f.artist))).copied()
    }
}

/// Out already, and recent for the follow: out since the
/// [`REACH_BACK_DAYS`] before it, and within the window. A release that
/// came out just before the follow, or while nothing could be got, comes
/// in too, but never a back catalog.
fn reaches_back(f: &Found, a: &FollowedArtist, now: i64) -> bool {
    let from = ymd((a.followed_at - REACH_BACK_DAYS * DAY).max(now - WINDOW_DAYS * DAY));
    f.date.len() == 10 && f.date.as_str() >= from.as_str() && f.date.as_str() <= ymd(now).as_str()
}

// ---------------------------------------------------------------- the radar

impl Radar {
    pub fn new(deps: RadarDeps) -> Self {
        Self { inner: Arc::new(deps), checking: Arc::default(), one: Arc::default(), missed: Arc::default() }
    }

    fn now(&self) -> i64 {
        (self.inner.clock)()
    }

    fn stored(&self) -> Stored {
        self.inner.db.read(|c| kv_get(c, STORE_KEY)).ok().flatten().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    fn save(&self, s: &Stored) -> AppResult<()> {
        let json = serde_json::to_string(s).map_err(|e| AppError::Internal(e.to_string()))?;
        self.inner.db.write(|c| kv_set(c, STORE_KEY, &json))
    }

    /// Artists an older build had auto-request on for become followed
    /// ones (followed when it was turned on), once. Returns how many.
    pub fn migrate_auto(&self) -> AppResult<usize> {
        let Some(raw) = self.inner.db.read(|c| kv_get(c, LEGACY_AUTO_KEY))? else { return Ok(0) };
        let old: Vec<LegacyAuto> = serde_json::from_str(&raw).unwrap_or_default();
        let mut all = self.inner.follows.list()?;
        let before = all.len();
        // The old switch was turned off: those artists only showed.
        let just_show = crate::settings::try_load(&self.inner.db)?.legacy_auto_request == Some(false);
        for a in old {
            if !a.id.trim().is_empty() && !all.iter().any(|f| f.id == a.id) && all.len() < crate::social::follows::MAX_FOLLOWS {
                all.push(FollowedArtist { id: a.id, title: a.name, thumb: None, followed_at: a.enabled_at, just_show, mbid: None });
            }
        }
        let n = all.len() - before;
        if n > 0 {
            self.inner.follows.save(&all)?;
        }
        self.inner.db.write(|c| kv_set(c, LEGACY_AUTO_KEY, "[]"))?;
        Ok(n)
    }

    /// Someone was just followed: with Lidarr ready and new albums got,
    /// the radar turns on, since it's what finds them. It goes through the
    /// settings like any change, so it's saved under the settings lock and
    /// reaches the user's other devices.
    pub async fn followed(&self, settings: &crate::settings::SettingsState) -> AppResult<()> {
        let s = settings.get().await?;
        if s.release_radar || !s.follow_get || !self.inner.lidarr.ready() {
            return Ok(());
        }
        let patch = crate::settings::SettingsPatch { release_radar: Some(true), ..Default::default() };
        let s = settings.set(patch).await?;
        self.inner.events.emit("settings://changed", serde_json::to_value(&s).unwrap_or_default());
        self.inner.events.emit(EVENT_CHANGED, Value::Null);
        Ok(())
    }

    /// Whether followed artists get their new music now: it's on in
    /// Settings, someone is followed to get it and Lidarr is ready. Then the
    /// daily look runs even with the Release radar shelf off, since it's
    /// what finds their new music.
    pub fn gets_follows(&self, s: &crate::settings::Settings) -> bool {
        s.follow_get && self.inner.lidarr.ready() && self.inner.follows.list().unwrap_or_default().iter().any(|f| !f.just_show)
    }

    /// Whether the daily look runs at all: the shelf is on, or follows get
    /// their new music.
    fn runs(&self, s: &crate::settings::Settings) -> bool {
        s.release_radar || self.gets_follows(s)
    }

    /// The artists to look at: every followed one (up to `MAX_FOLLOWED`),
    /// then those played most while there's room. One entry per artist (by
    /// folded name).
    pub fn artists(&self) -> Vec<RadarArtist> {
        self.artists_with(true)
    }

    /// [`Self::artists`], with those played most only when `top`.
    fn artists_with(&self, top: bool) -> Vec<RadarArtist> {
        let mut out: Vec<RadarArtist> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut add = |a: RadarArtist, cap: usize| {
            let k = fold_artist(&a.name);
            if !k.is_empty() && out.len() < cap && seen.insert(k) {
                out.push(a);
            }
        };
        for f in self.inner.follows.list().unwrap_or_default() {
            add(RadarArtist { id: Some(f.id), name: f.title }, MAX_FOLLOWED);
        }
        if top {
            for a in self.inner.top.top(TOP_ARTISTS) {
                add(a, MAX_ARTISTS);
            }
        }
        out
    }

    /// Whether a look is due: the setting on, MusicBrainz usable, and about
    /// a day since the last (an hour after one that failed).
    pub fn due(&self) -> bool {
        let s = crate::settings::load(&self.inner.db);
        if !self.runs(&s) || !(self.inner.usable)() {
            return false;
        }
        let st = self.stored();
        let now = self.now();
        st.checked_at.is_none_or(|t| now - t >= CHECK_EVERY) && st.tried_at.is_none_or(|t| now - t >= RETRY_AFTER)
    }

    pub fn checking(&self) -> bool {
        self.checking.load(Ordering::Relaxed)
    }

    /// One look: MusicBrainz for every artist, then announcements and
    /// asks for new albums by followed artists. Fails when MusicBrainz
    /// can't be asked (what was found before stays).
    pub async fn check(&self) -> AppResult<Outcome> {
        let _one = self.one.lock().await;
        let s = crate::settings::load(&self.inner.db);
        if !self.runs(&s) {
            return Ok(Outcome::default());
        }
        if !(self.inner.usable)() {
            return Err(AppError::Network("MusicBrainz can't be reached right now.".into()));
        }
        self.checking.store(true, Ordering::Relaxed);
        self.inner.events.emit(EVENT_CHANGED, Value::Null);
        let r = self.look(&s).await;
        self.checking.store(false, Ordering::Relaxed);
        self.inner.events.emit(EVENT_CHANGED, Value::Null);
        r
    }

    async fn look(&self, s: &crate::settings::Settings) -> AppResult<Outcome> {
        let now = self.now();
        if let Err(e) = self.migrate_auto() {
            tracing::debug!("release radar: old auto-request artists: {e}");
        }
        let mut st = self.stored();
        st.tried_at = Some(now);
        let _ = self.save(&st);

        // Who, with their MusicBrainz ids.
        let mut wants: BTreeMap<String, Want> = BTreeMap::new();
        // Every name resolved, so two follows of one artist both know the id.
        let mut names: BTreeMap<String, String> = BTreeMap::new();
        let sure: BTreeMap<String, String> =
            self.inner.follows.list().unwrap_or_default().into_iter().filter_map(|f| Some((f.id, f.mbid?))).collect();
        // With the shelf off, only followed artists are looked at.
        for a in self.artists_with(s.release_radar) {
            let mbid = match a.id.as_ref().and_then(|id| sure.get(id)) {
                Some(m) => Some(m.clone()),
                None => self.inner.mbids.artist_mbid(a.id.as_deref().unwrap_or_default(), &a.name).await,
            };
            if let Some(m) = mbid.map(|m| m.to_ascii_lowercase()).filter(|m| is_mbid(m)) {
                names.insert(fold_artist(&a.name), m.clone());
                wants.entry(m.clone()).or_insert(Want { name: a.name, mbid: Some(m), artist_id: a.id });
            }
        }

        // Their release groups since the window opened.
        let from = ymd(now - WINDOW_DAYS * DAY);
        let ids: Vec<String> = wants.keys().cloned().collect();
        let mut groups: Vec<(String, Group)> = Vec::new();
        for chunk in ids.chunks(BATCH) {
            for page in 0..MAX_PAGES {
                let Some(v) = self.inner.mb.get(&search_url(chunk, &from, page * 100)).await? else { break };
                let got = parse_search(&v);
                let n = v.get("release-groups").and_then(Value::as_array).map_or(0, Vec::len);
                for g in got {
                    let Some(m) = g.credit.first().map(|c| c.id.clone()) else { continue };
                    if let Some(w) = wants.get(&m)
                        && fits(&g, w)
                        && g.first_release.as_str() >= from.as_str()
                    {
                        groups.push((m, g));
                    }
                }
                let total = v.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
                if n < 100 || (page + 1) * 100 >= total {
                    break;
                }
            }
        }

        // Merge with what was found before.
        let known: HashSet<String> = st.known.iter().cloned().collect();
        let before: HashMap<String, Found> = st.items.iter().map(|f| (f.release_group_id.clone(), f.clone())).collect();
        let mut items: Vec<Found> = Vec::new();
        let mut new: Vec<Found> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for (m, g) in groups {
            if !seen.insert(g.id.clone()) {
                continue;
            }
            let w = &wants[&m];
            let f = match before.get(&g.id) {
                Some(old) => Found { title: g.title.clone(), date: g.first_release.clone(), ..old.clone() },
                None => {
                    let f = Found {
                        release_group_id: g.id.clone(),
                        title: g.title.clone(),
                        artist: w.name.clone(),
                        artist_id: w.artist_id.clone(),
                        artist_mbid: m.clone(),
                        kind: g.primary.clone().unwrap_or_default(),
                        date: g.first_release.clone(),
                        found_at: now,
                        baseline: !known.contains(&m) || (!st.leads && g.credit.len() > 1),
                    };
                    if !f.baseline {
                        new.push(f.clone());
                    }
                    f
                }
            };
            items.push(f);
        }
        items.sort_by(|a, b| b.date.cmp(&a.date).then(a.title.cmp(&b.title)));
        items.truncate(MAX_ITEMS);
        st.items = items;
        st.known = wants.keys().cloned().collect();
        st.mbids = names;
        st.leads = true;
        st.checked_at = Some(now);
        self.save(&st)?;

        if s.release_radar
            && s.radar_notify
            && !self.inner.private_session.load(Ordering::Relaxed)
            && let Some((t, b)) = notice(&new)
        {
            self.inner.notifier.notify(&t, &b);
        }

        let (auto, waiting) = self.auto_request(s, &mut st, now).await?;
        if let Some((t, b)) = summary(&auto, waiting, s.auto_request_cap) {
            self.inner.notifier.notify(&t, &b);
        }
        Ok(Outcome { new, auto, waiting })
    }

    /// Ask Lidarr for new albums by followed artists (not the ones set to
    /// just show), up to the daily cap. Returns what was made, and how many
    /// wait for another day.
    async fn auto_request(&self, s: &crate::settings::Settings, st: &mut Stored, now: i64) -> AppResult<(Vec<RequestRecord>, usize)> {
        let follows: Vec<FollowedArtist> = self.inner.follows.list()?.into_iter().filter(|f| !f.just_show).collect();
        self.pass_over_older(s, &follows, st, now)?;
        if !s.follow_get || follows.is_empty() || !self.inner.lidarr.ready() {
            return Ok((Vec::new(), 0));
        }
        let mbids = st.mbids.clone();
        let of = FollowsOf::new(&follows, &mbids);
        let now_getting = st.getting.clone().unwrap_or_default();
        if s.follow_recent {
            self.reach_back_once(&of, &now_getting, st, now)?;
        }
        let tried: HashSet<String> = st.auto_tried.iter().cloned().collect();
        // New since the follow: listed since, or announced before and out since.
        let fresh = |f: &Found| of.of(f).is_some_and(|a| (!f.baseline && f.found_at > a.followed_at) || f.out_after(f.found_at.max(a.followed_at)));
        let mut todo: Vec<(bool, Found)> = st
            .items
            .iter()
            .filter(|f| now_getting.takes(f) && !tried.contains(&f.release_group_id))
            .filter_map(|f| {
                let a = of.of(f)?;
                if fresh(f) {
                    Some((true, f.clone()))
                } else {
                    (s.follow_recent && reaches_back(f, a, now)).then(|| (false, f.clone()))
                }
            })
            .collect();
        // What's new goes first, then recent ones, newest first.
        todo.sort_by(|(fa, a), (fb, b)| {
            fb.cmp(fa).then_with(|| if *fa { a.date.cmp(&b.date) } else { b.date.cmp(&a.date) }).then(a.title.cmp(&b.title))
        });
        let today = now.div_euclid(DAY);
        let used = self
            .inner
            .lidarr
            .requests()
            .iter()
            .filter(|r| r.auto && r.state != RequestState::Failed && r.created_at.div_euclid(DAY) == today)
            .count();
        // Every device's and Bridge's asks count (this one's list holds what a Bridge sent back).
        let used = used.max(self.inner.lidarr.asked_on(today));
        let mut left = (s.auto_request_cap as usize).saturating_sub(used);
        let mut made = Vec::new();
        let mut waiting = 0;
        for (fresh, f) in todo {
            // Already on the list (asked for by hand, or by a Bridge): nothing to ask.
            if self.inner.lidarr.requests().iter().any(|r| r.release_group_id.eq_ignore_ascii_case(&f.release_group_id)) {
                st.auto_tried.push(f.release_group_id.clone());
                self.save(st)?;
                continue;
            }
            // A recent one the library already has (got by hand, or there
            // under its own title) isn't asked for.
            if !fresh && self.in_library(&f) {
                st.auto_tried.push(f.release_group_id.clone());
                self.save(st)?;
                continue;
            }
            if left == 0 {
                waiting += 1;
                continue;
            }
            // One device asks: the others leave it to the claim's holder,
            // and a new claim waits until it has settled (the next pass).
            match self.inner.lidarr.claim(&format!("follow:{}", f.release_group_id)) {
                Ok(ClaimState::Ours) => {}
                Ok(ClaimState::Theirs(_)) => {
                    st.auto_tried.push(f.release_group_id.clone());
                    self.save(st)?;
                    continue;
                }
                Ok(ClaimState::Settling) => continue,
                Err(e) => {
                    tracing::debug!("release radar: claim: {e}");
                    continue;
                }
            }
            // The id the look found them by goes along, so the request checks
            // the credit by id, whatever name MusicBrainz gives them.
            let input = RequestInput {
                release_group_id: f.release_group_id.clone(),
                title: f.title.clone(),
                artist: f.artist.clone(),
                artist_id: f.artist_id.clone(),
                artist_mbid: is_mbid(&f.artist_mbid).then(|| f.artist_mbid.clone()),
                typed: None,
            };
            let rec = self.inner.lidarr.request_auto(input).await?;
            st.auto_tried.push(f.release_group_id.clone());
            self.save(st)?;
            if rec.state != RequestState::Failed {
                left -= 1;
                self.inner.lidarr.note_asked(today);
            }
            made.push(rec);
        }
        Ok((made, waiting))
    }

    /// Releases already on the radar that weren't being got at the last
    /// pass (or found before this build got them at all) are passed over:
    /// getting starts with what's found from now on, except what came out
    /// recently for its follow ([`reaches_back`]).
    fn pass_over_older(&self, s: &crate::settings::Settings, follows: &[FollowedArtist], st: &mut Stored, now: i64) -> AppResult<()> {
        let mut artists: Vec<String> = follows.iter().map(|f| fold_artist(&f.title)).collect();
        artists.sort();
        artists.dedup();
        let mut mbids: Vec<String> = follows.iter().filter_map(|f| follow_mbid(f, &st.mbids)).collect();
        mbids.sort();
        mbids.dedup();
        let next = Getting { at: now, get: s.follow_get, singles: s.follow_singles, artists, mbids };
        // A pass from before ids were kept: an artist it got for, it got
        // for under any name.
        let before = st.getting.clone().map(|mut b| {
            if b.mbids.is_empty() {
                b.mbids = follows.iter().filter(|f| b.artists.contains(&fold_artist(&f.title))).filter_map(|f| follow_mbid(f, &st.mbids)).collect();
            }
            b
        });
        let tried: HashSet<String> = st.auto_tried.iter().cloned().collect();
        let of = FollowsOf::new(follows, &st.mbids);
        let passed: Vec<String> = st
            .items
            .iter()
            // One still to come out isn't older than anything.
            .filter(|f| !tried.contains(&f.release_group_id) && next.takes(f) && !f.out_after(now))
            // Nor is one out recently for its follow.
            .filter(|f| !(s.follow_recent && of.of(f).is_some_and(|a| reaches_back(f, a, now))))
            .filter(|f| match &before {
                // A first pass: anything already on the radar stays shown only.
                None => !f.baseline,
                Some(b) => !b.takes(f) && f.found_at <= b.at,
            })
            .map(|f| f.release_group_id.clone())
            .collect();
        st.auto_tried.extend(passed);
        st.getting = Some(next);
        self.save(st)
    }

    /// Once: recent releases an older build passed over (never asked for,
    /// on no device's list) are let through, so what came out while
    /// following couldn't get anything still comes in.
    fn reach_back_once(&self, of: &FollowsOf, getting: &Getting, st: &mut Stored, now: i64) -> AppResult<()> {
        if st.reached_back {
            return Ok(());
        }
        let listed: HashSet<String> = self.inner.lidarr.requests().into_iter().map(|r| r.release_group_id.to_ascii_lowercase()).collect();
        let back: HashSet<String> = st
            .items
            .iter()
            .filter(|f| getting.takes(f) && of.of(f).is_some_and(|a| reaches_back(f, a, now)))
            .map(|f| f.release_group_id.clone())
            // Anything asked for was claimed first (a request cancelled or
            // cleared since is off the list, but its claim stays).
            .filter(|id| {
                !listed.contains(&id.to_ascii_lowercase()) && !self.inner.lidarr.asked_before(id) && !self.inner.lidarr.claimed(&format!("follow:{id}"))
            })
            .collect();
        st.auto_tried.retain(|id| !back.contains(id));
        st.reached_back = true;
        self.save(st)
    }

    /// The library has an album of this title by the artist.
    fn in_library(&self, f: &Found) -> bool {
        self.inner
            .db
            .read(|c| Ok(clash(&f.title, &library_albums(c, f.artist_id.as_deref(), &f.artist)?).is_some()))
            .unwrap_or(false)
    }

    /// Ask for new albums found earlier that are still to get (a claim
    /// that has settled since the look, or Lidarr ready again). Says so
    /// only when something was asked for.
    pub async fn get_waiting(&self) -> AppResult<Vec<RequestRecord>> {
        let _one = self.one.lock().await;
        let s = crate::settings::load(&self.inner.db);
        if !self.runs(&s) {
            return Ok(Vec::new());
        }
        let mut st = self.stored();
        let (made, waiting) = self.auto_request(&s, &mut st, self.now()).await?;
        if !made.is_empty()
            && let Some((t, b)) = summary(&made, waiting, s.auto_request_cap)
        {
            self.inner.notifier.notify(&t, &b);
        }
        if !made.is_empty() {
            self.inner.events.emit(EVENT_CHANGED, Value::Null);
        }
        Ok(made)
    }

    /// What this device hands its Bridges (`bridge`): the follows that get
    /// new albums, with the MusicBrainz ids its last look found, and the
    /// settings. An artist followed since the last look has theirs looked
    /// up here, a few at a time and not while a look runs, so the Bridge
    /// can look for them before this device's next look.
    pub async fn bridge_plan(&self) -> bridge::RadarPlan {
        let s = crate::settings::load(&self.inner.db);
        // Following gets new music whether the shelf shows or not; a device
        // following nobody to get it hands over nothing new.
        let on = s.follow_get && self.inner.follows.list().unwrap_or_default().iter().any(|f| !f.just_show);
        let mut ids = self.stored().mbids;
        if on && let Ok(_one) = self.one.try_lock() {
            let now = self.now();
            let missing: Vec<FollowedArtist> = self
                .inner
                .follows
                .list()
                .unwrap_or_default()
                .into_iter()
                .filter(|f| !f.just_show && f.mbid.is_none() && !ids.contains_key(&fold_artist(&f.title)))
                .filter(|f| self.missed.lock().get(&f.id).is_none_or(|t| now - *t >= DAY))
                .take(PLAN_LOOKUPS)
                .collect();
            let mut found = BTreeMap::new();
            for f in missing {
                match self.inner.mbids.artist_mbid(&f.id, &f.title).await.map(|m| m.to_ascii_lowercase()).filter(|m| is_mbid(m)) {
                    Some(m) => {
                        found.insert(fold_artist(&f.title), m);
                    }
                    None => {
                        self.missed.lock().insert(f.id, now);
                    }
                }
            }
            if !found.is_empty() {
                let mut st = self.stored();
                st.mbids.extend(found.clone());
                if let Err(e) = self.save(&st) {
                    tracing::debug!("release radar: {e}");
                }
                ids.extend(found);
            }
        }
        let follows = if on {
            self.inner
                .follows
                .list()
                .unwrap_or_default()
                .into_iter()
                .filter(|f| !f.just_show)
                .take(MAX_FOLLOWED)
                .map(|f| {
                    let mbid = f.mbid.or_else(|| ids.get(&fold_artist(&f.title)).cloned());
                    bridge::PlanFollow { id: f.id, title: f.title, mbid, followed_at: f.followed_at }
                })
                .collect()
        } else {
            Vec::new()
        };
        bridge::RadarPlan { on, singles: s.follow_singles, recent: s.follow_recent, cap: s.auto_request_cap, follows }
    }

    /// Whether a followed artist's new music comes in, and if not, why.
    pub fn follow_status(&self, id: &str) -> FollowStatus {
        let no = |line: String| FollowStatus { followed: true, getting: false, line };
        let Some(f) = self.inner.follows.list().unwrap_or_default().into_iter().find(|f| f.id == id) else {
            return FollowStatus { followed: false, getting: false, line: String::new() };
        };
        let s = crate::settings::load(&self.inner.db);
        if f.just_show {
            return no("Set to just show new releases, so nothing comes in by itself.".into());
        }
        if !s.follow_get {
            return no("Getting new music for artists you follow is off in Settings.".into());
        }
        if !self.inner.lidarr.ready() {
            return no(self.inner.lidarr.not_ready_why());
        }
        if !(self.inner.usable)() {
            return no("Finding new releases needs MusicBrainz, which is off or out of reach right now.".into());
        }
        let st = self.stored();
        let Some(mbid) = follow_mbid(&f, &st.mbids) else {
            return if st.checked_at.is_some_and(|t| t >= f.followed_at) {
                no(format!("Platter couldn't tell which artist {} is on MusicBrainz, so it can't watch for their new releases.", f.title))
            } else {
                FollowStatus { followed: true, getting: true, line: format!("Platter starts watching for {}'s new releases within a day.", f.title) }
            };
        };
        let theirs = |r: &RequestRecord| {
            r.auto && (r.artist_mbid.as_deref().is_some_and(|m| m.eq_ignore_ascii_case(&mbid)) || fold_artist(&r.artist) == fold_artist(&f.title))
        };
        let last = self.inner.lidarr.requests().into_iter().filter(|r| theirs(r)).max_by_key(|r| r.created_at);
        let kinds = if s.follow_singles { "New albums and singles" } else { "New albums and EPs" };
        let mut line = format!("{kinds} come in by themselves.");
        if let Some(r) = last.as_ref().filter(|r| r.state == RequestState::Failed) {
            let why = r.message.clone().unwrap_or_default();
            line = format!("{line} The last one, {}, couldn't be got. {why}", r.title).trim_end().to_string();
        } else if let Some(newest) = st.items.iter().filter(|x| x.artist_mbid.eq_ignore_ascii_case(&mbid)).max_by(|a, b| a.date.cmp(&b.date)) {
            line = format!("{line} Newest: {}, {}.", newest.title, plain_date(&newest.date));
        }
        FollowStatus { followed: true, getting: true, line }
    }

    /// Something the page shows changed elsewhere (a Bridge's requests).
    pub fn changed(&self) {
        self.inner.events.emit(EVENT_CHANGED, Value::Null);
    }

    /// The page (and the Home shelf).
    pub fn page(&self) -> AppResult<RadarPage> {
        let s = crate::settings::load(&self.inner.db);
        let st = self.stored();
        let lidarr_ready = self.inner.lidarr.ready();
        let artists = self.artists().len() as u32;
        if !s.release_radar {
            return Ok(RadarPage { shown: false, items: Vec::new(), checked_at: st.checked_at, checking: false, lidarr_ready, artists });
        }
        let requests = self.inner.lidarr.requests();
        let from = ymd(self.now() - WINDOW_DAYS * DAY);
        let last = st.items.iter().map(|f| f.found_at).max().unwrap_or(0);
        let items = self.inner.db.read(|c| {
            let mut libs: HashMap<String, Vec<mbpick::LibraryAlbum>> = HashMap::new();
            let mut out = Vec::new();
            for f in st.items.iter().filter(|f| f.date.as_str() >= from.as_str()) {
                let key = fold_artist(&f.artist);
                if !libs.contains_key(&key) {
                    libs.insert(key.clone(), library_albums(c, f.artist_id.as_deref(), &f.artist)?);
                }
                let lib = &libs[&key];
                let hit = clash(&f.title, lib);
                let req = requests.iter().find(|r| r.release_group_id == f.release_group_id);
                out.push(RadarItem {
                    release_group_id: f.release_group_id.clone(),
                    title: f.title.clone(),
                    artist: f.artist.clone(),
                    artist_id: f.artist_id.clone(),
                    kind: f.kind.clone(),
                    date: f.date.clone(),
                    thumb: cover_thumb(&f.release_group_id),
                    library_album_id: hit.filter(|a| !a.unreleased).map(|a| a.id.clone()),
                    request: req.map(|r| r.state),
                    auto: req.is_some_and(|r| r.auto),
                    refusal: hit
                        .filter(|a| a.unreleased)
                        .map(|a| Refusal::TitleClash { title: a.title.clone(), unreleased: true }.message()),
                    new: !f.baseline && f.found_at == last && st.checked_at.is_some_and(|t| t == last),
                });
            }
            Ok(out)
        })?;
        Ok(RadarPage { shown: true, items, checked_at: st.checked_at, checking: self.checking(), lidarr_ready, artists })
    }
}

/// Startup work goes first.
const START_DELAY: Duration = Duration::from_secs(180);
/// How often it asks whether a look is due.
const LOOK_EVERY: Duration = Duration::from_secs(30 * 60);

/// The daily look, for the life of the app.
pub async fn watch(r: Radar) {
    tokio::time::sleep(START_DELAY).await;
    loop {
        if r.due() {
            match r.check().await {
                Ok(o) => tracing::debug!(new = o.new.len(), auto = o.auto.len(), "release radar"),
                Err(e) => tracing::debug!("release radar: {e}"),
            }
        } else if let Err(e) = r.get_waiting().await {
            tracing::debug!("release radar: {e}");
        }
        tokio::time::sleep(LOOK_EVERY).await;
        crate::platform::foreground::settled().await;
    }
}
