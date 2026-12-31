//! Connect your account: the user's playlists, liked songs, saved albums and
//! followed artists read through the streaming service's official Web API, with the user's
//! own developer app (their Client ID, PKCE, no secret).
//!
//! Listening history comes from the account data download. Only playlists
//! the user owns or collaborates on can be read (the API returns other
//! people's playlists without their songs); those are counted in the report
//! so the user knows to use the download.
//!
//! A sign-in from before liked songs were read isn't allowed to read them:
//! playlists go on as before and the status asks to sign in again
//! (`moreAccess`). Until then a playlist the user made of their liked songs
//! under the name Platter suggests (`import::LIKED_LIST_NAME`) comes in as
//! liked songs.
//!
//! What's read goes through the same pipeline as a file import (source
//! `streaming-account`): matched to the library (ISRC first, the API has
//! it), into the import tables, the Missing list and playlist saving.
//! Reading again updates the playlists it finds and never removes one, so
//! the user's imported lists stay until they remove them.
//!
//! Keep in step: while the app runs and the account is connected, it looks
//! again every hour (on by default). A look skips what hasn't changed since
//! the last one ([`Seen`]); once a day, and when asked to, everything is read.
//!
//! Work: the reads are async on the shared runtime, one at a time; the
//! matching and the write run on one blocking thread.

pub mod api;
pub mod callback;
pub mod commands;
pub mod follows;
pub mod pkce;

#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use serde::Serialize;
use serde_json::Value;

use super::{Parsed, PlaylistIn, SongIn};
use crate::db::DbHandle;
use crate::error::AppError;
use crate::plex::keychain::TokenStore;
use crate::plex::state::EventSink;
use crate::web::Web;
use api::{Api, Endpoints, PAGE};
use follows::Follower;

/// The import source id.
pub const SOURCE: &str = "streaming-account";
/// The keychain account holding the developer app's Client ID.
pub const CLIENT_ACCOUNT: &str = "import-account-client-id";
/// The status event.
pub const EVENT: &str = "streaming-account://status";
/// What to register in the developer app. The dashboard only takes a loopback
/// address with a port; a sign-in may then use any port, so each one picks a
/// free one.
pub const REDIRECT_TO_REGISTER: &str = "http://127.0.0.1:8000/callback";
/// How often the background check looks whether a read is due.
const CHECK_EVERY: Duration = Duration::from_secs(5 * 60);
/// Between two looks.
const LOOK_MS: i64 = 60 * 60 * 1000;
/// Everything is read again, changed or not, this often.
const FULL_MS: i64 = 24 * 60 * 60 * 1000;
/// When the kept sign-in was made (unix ms).
pub(super) const SIGNED_KEY: &str = "import.account.signedAt";
/// Where [`Seen`] is kept.
const SEEN_KEY: &str = "import.account.seen";

/// What the last read saw, so a look can skip what hasn't changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Seen {
    /// Playlist id to its version and name.
    playlists: std::collections::BTreeMap<String, String>,
    /// How many and the newest ([`list_mark`]).
    liked: Option<String>,
    albums: Option<String>,
    /// Unix ms of the last read of everything.
    full_at: i64,
    /// The account it was read from.
    account: String,
}

/// How many a newest-first list has, and its newest entry.
fn list_mark(page: &Value) -> Option<String> {
    let total = page.get("total").and_then(Value::as_u64)?;
    let first = page.pointer("/items/0");
    let at = first.and_then(|i| i.get("added_at")).and_then(Value::as_str).unwrap_or_default();
    let uri = first.and_then(|i| i.pointer("/track/uri").or_else(|| i.pointer("/album/uri"))).and_then(Value::as_str).unwrap_or_default();
    Some(format!("{total}|{at}|{uri}"))
}

/// Why something stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fail {
    /// No network, or Go offline is on.
    Offline(String),
    /// The sign-in or the service said no.
    Refused(String),
    /// The kept sign-in stopped working; sign in again.
    Expired,
    /// Too many requests; try again after this many seconds.
    RateLimited(u64),
    /// This one thing can't be read (another person's playlist).
    Forbidden(String),
    /// The user pressed Stop.
    Stopped,
    Other(String),
}

impl From<Fail> for AppError {
    fn from(f: Fail) -> Self {
        match f {
            Fail::Offline(m) => AppError::Network(m),
            Fail::Refused(m) | Fail::Forbidden(m) => AppError::Auth(m),
            Fail::Expired => AppError::Auth("Sign in again.".into()),
            Fail::RateLimited(s) => AppError::Server(format!("Too many requests. Try again in {s} seconds.")),
            Fail::Stopped => AppError::Invalid("Stopped.".into()),
            Fail::Other(m) => AppError::Internal(m),
        }
    }
}

/// The settings this reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    /// The source is on in Settings > Library import.
    pub enabled: bool,
    /// The developer app's Client ID. Kept in the keychain (this device),
    /// filled in by the service; settings never hold it.
    pub client_id: String,
    /// Keep in step: look again by itself.
    pub recheck: bool,
    pub parts: Parts,
}

/// What comes over, and whether what leaves there leaves here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Parts {
    pub liked: bool,
    pub playlists: bool,
    pub albums: bool,
    pub follows: bool,
    pub remove: bool,
}

impl Default for Parts {
    fn default() -> Self {
        Parts { liked: true, playlists: true, albums: true, follows: true, remove: true }
    }
}

impl Config {
    pub fn from_settings(s: &crate::settings::Settings) -> Self {
        Config {
            enabled: s.import_sources.iter().any(|x| x == SOURCE),
            client_id: String::new(),
            recheck: s.streaming_recheck,
            parts: Parts {
                liked: s.streaming_liked,
                playlists: s.streaming_playlists,
                albums: s.streaming_albums,
                follows: s.streaming_follows,
                remove: s.streaming_remove,
            },
        }
    }
}

/// Where the connection stands, for the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum State {
    /// No Client ID yet.
    NotSetUp,
    /// A Client ID, not signed in.
    SignedOut,
    SigningIn,
    Connected,
    Reading,
    /// The sign-in or the service said no (`message` says why).
    Refused,
    /// The kept sign-in stopped working.
    Expired,
    /// Too many requests (`retryAt`).
    RateLimited,
    Offline,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountStatus {
    pub state: State,
    /// What to register in the developer app.
    pub redirect_uri: &'static str,
    /// The account's display name, once read this run.
    pub name: Option<String>,
    /// Why it stopped, or what the last read left out.
    pub message: Option<String>,
    /// Unix ms when a rate limit ends.
    pub retry_at: Option<i64>,
    /// Playlists read so far and to read, while reading.
    pub done: u64,
    pub total: u64,
    /// Unix ms of the last read that finished.
    pub last_read: Option<i64>,
    /// This sign-in may not read liked songs, saved albums or followed
    /// artists; signing in again lets it.
    pub more_access: bool,
    /// Artists followed in the account that Platter follows too.
    pub followed: u64,
    /// The ones it couldn't be sure of, by name.
    pub unmatched: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Phase {
    Idle,
    SigningIn,
    Reading { done: u64, total: u64 },
    /// Rate limited until this unix ms.
    Limited(i64),
    Failed(Fail),
}

/// Opens a link in the system browser.
pub type OpenLink = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

pub struct Deps {
    pub web: Arc<dyn Web>,
    pub keys: Arc<dyn TokenStore>,
    pub db: DbHandle,
    pub events: Arc<dyn EventSink>,
    pub open: OpenLink,
    /// The settings now.
    pub config: Arc<dyn Fn() -> Config + Send + Sync>,
    /// Unix ms.
    pub clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub ends: Endpoints,
    /// How long a sign-in waits for the browser.
    pub sign_in_wait: Duration,
}

struct Inner {
    deps: Deps,
    api: Api,
    phase: Mutex<Phase>,
    name: Mutex<Option<String>>,
    /// A sign-in or read is under way.
    busy: AtomicBool,
    /// The last read wasn't allowed to read liked songs or saved albums.
    more_access: AtomicBool,
    /// The sign-in is being handed to the server: nothing uses it here.
    held: AtomicBool,
    /// Following in Platter, once the app has it.
    follower: Mutex<Option<Arc<dyn Follower>>>,
}

/// What one read found.
struct Found {
    parsed: Parsed,
    seen: Seen,
    /// Followed artists; None when they couldn't be read.
    artists: Option<Vec<follows::Artist>>,
    /// Songs by the service's artist id ([`follows::songs_by`]).
    songs_by: std::collections::HashMap<String, Vec<String>>,
    whole: Whole,
}

/// The lists read in full, down to the last row, so a song missing from one
/// was taken off it.
#[derive(Debug, Clone, Default)]
struct Whole {
    liked: bool,
    /// By name key.
    playlists: Vec<String>,
}

impl Whole {
    /// Nothing to compare when what leaves there stays here.
    fn kept(self, remove: bool) -> Self {
        if remove { self } else { Whole::default() }
    }
}

#[derive(Clone)]
pub struct AccountImport(Arc<Inner>);

/// Clears `busy` when a run ends, however it ends.
struct Busy<'a>(&'a AtomicBool);
impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl AccountImport {
    pub fn new(deps: Deps) -> Self {
        let api = Api::new(deps.web.clone(), deps.keys.clone(), deps.ends.clone(), deps.clock.clone());
        AccountImport(Arc::new(Inner { deps, api, phase: Mutex::new(Phase::Idle), name: Mutex::new(None), busy: AtomicBool::new(false), more_access: AtomicBool::new(false), held: AtomicBool::new(false), follower: Mutex::new(None) }))
    }

    /// Where followed artists go.
    pub fn set_follower(&self, f: Arc<dyn Follower>) {
        *self.0.follower.lock() = Some(f);
    }

    fn known(&self) -> follows::Known {
        self.read_known().unwrap_or_default()
    }

    fn read_known(&self) -> Result<follows::Known, AppError> {
        match self.0.deps.db.read(|c| crate::db::store::kv_get(c, follows::KNOWN_KEY))? {
            Some(s) => serde_json::from_str(&s).map_err(|e| AppError::Internal(e.to_string())),
            None => Ok(Default::default()),
        }
    }

    /// The settings, with the Client ID from the keychain.
    fn cfg(&self) -> Config {
        let mut c = (self.0.deps.config)();
        c.client_id = self.client_id().unwrap_or_default();
        c
    }

    /// The Client ID kept in the keychain.
    pub fn client_id(&self) -> Option<String> {
        self.0.deps.keys.get(CLIENT_ACCOUNT).ok().flatten().map(|t| t.expose().to_string())
    }

    /// Keeps a new Client ID (letters and digits), or removes it with None
    /// or an empty one. A different app can't use the old sign-in, so a
    /// change signs out.
    pub fn set_client_id(&self, id: Option<&str>) -> Result<AccountStatus, AppError> {
        let id = id.map(str::trim).unwrap_or_default();
        if !id.is_empty() && !(id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric())) {
            return Err(AppError::Invalid("A Client ID is the letters and digits on your developer app's page.".into()));
        }
        if self.client_id().unwrap_or_default() == id {
            return Ok(self.status());
        }
        self.sign_out();
        if id.is_empty() {
            self.0.deps.keys.delete(CLIENT_ACCOUNT)?;
        } else {
            self.0.deps.keys.set(CLIENT_ACCOUNT, &crate::plex::token::Token::new(id)?)?;
        }
        self.emit();
        Ok(self.status())
    }

    fn now(&self) -> i64 {
        (self.0.deps.clock)()
    }

    fn last_read(&self) -> Option<i64> {
        self.0
            .deps
            .db
            .read(|c| {
                use rusqlite::OptionalExtension;
                Ok(c.query_row("SELECT imported_at FROM import_sources WHERE source = ?1", [SOURCE], |r| r.get::<_, i64>(0)).optional()?)
            })
            .ok()
            .flatten()
    }

    pub fn status(&self) -> AccountStatus {
        let cfg = self.cfg();
        let signed_in = self.0.api.signed_in();
        let phase = self.0.phase.lock().clone();
        let (followed, unmatched) = follows::summary(&self.known());
        let mut st = AccountStatus {
            state: State::SignedOut,
            redirect_uri: REDIRECT_TO_REGISTER,
            name: self.0.name.lock().clone(),
            message: None,
            retry_at: None,
            done: 0,
            total: 0,
            last_read: self.last_read(),
            more_access: signed_in && self.0.more_access.load(Ordering::SeqCst),
            followed,
            unmatched,
        };
        if cfg.client_id.is_empty() {
            st.state = State::NotSetUp;
            st.name = None;
            return st;
        }
        st.state = match phase {
            Phase::SigningIn => State::SigningIn,
            Phase::Reading { done, total } => {
                st.done = done;
                st.total = total;
                State::Reading
            }
            Phase::Failed(Fail::Expired) => State::Expired,
            Phase::Failed(Fail::Refused(m)) => {
                st.message = Some(m);
                State::Refused
            }
            Phase::Failed(Fail::Offline(_)) => {
                st.message = Some("You're offline. Platter looks again once you're back.".into());
                State::Offline
            }
            Phase::Limited(at) => {
                if self.now() < at {
                    st.retry_at = Some(at);
                    State::RateLimited
                } else if signed_in {
                    State::Connected
                } else {
                    State::SignedOut
                }
            }
            Phase::Failed(Fail::Other(m)) | Phase::Failed(Fail::Forbidden(m)) => {
                st.message = Some(m);
                if signed_in { State::Connected } else { State::SignedOut }
            }
            Phase::Failed(Fail::Stopped) | Phase::Failed(Fail::RateLimited(_)) | Phase::Idle => {
                if signed_in {
                    State::Connected
                } else {
                    State::SignedOut
                }
            }
        };
        if !signed_in {
            st.name = None;
        }
        st
    }

    fn set_phase(&self, p: Phase) {
        let p = match p {
            Phase::Failed(Fail::RateLimited(secs)) => {
                let wait = i64::try_from(secs.min(24 * 3600)).unwrap_or(0).saturating_mul(1000);
                Phase::Limited(self.now().saturating_add(wait))
            }
            p => p,
        };
        *self.0.phase.lock() = p;
        self.emit();
    }

    fn emit(&self) {
        let st = self.status();
        self.0.deps.events.emit(EVENT, serde_json::to_value(&st).unwrap_or(Value::Null));
    }

    /// Stops a sign-in or a read.
    pub fn cancel(&self) {
        self.0.api.cancel.store(true, Ordering::SeqCst);
    }

    /// Signs out: the refresh token leaves the keychain. What was imported
    /// stays (Settings has "Remove imported data" for that).
    pub fn sign_out(&self) -> AccountStatus {
        self.cancel();
        let r = self.0.api.forget();
        *self.0.name.lock() = None;
        self.set_phase(match r {
            Ok(()) => Phase::Idle,
            Err(f) => Phase::Failed(f),
        });
        self.status()
    }

    fn take_busy(&self) -> Option<Busy<'_>> {
        if self.0.busy.swap(true, Ordering::SeqCst) {
            return None;
        }
        self.0.api.cancel.store(false, Ordering::SeqCst);
        Some(Busy(&self.0.busy))
    }

    /// Signs in through the browser: a one-off listener on 127.0.0.1, the
    /// sign-in page in the system browser, then the code for tokens.
    pub async fn sign_in(&self) -> AccountStatus {
        let cfg = self.cfg();
        if cfg.client_id.is_empty() || !cfg.enabled {
            return self.status();
        }
        let Some(_busy) = self.take_busy() else { return self.status() };
        self.set_phase(Phase::SigningIn);
        let r = self.sign_in_inner(&cfg.client_id).await;
        self.set_phase(match r {
            Ok(()) => Phase::Idle,
            Err(f) => Phase::Failed(f),
        });
        self.status()
    }

    async fn sign_in_inner(&self, client_id: &str) -> Result<(), Fail> {
        let listener = callback::bind().await?;
        let port = listener.local_addr().map_err(|e| Fail::Other(e.to_string()))?.port();
        let redirect = callback::redirect_uri(port);
        let verifier = pkce::verifier();
        let state = pkce::state();
        let url = self.0.api.authorize_url(client_id, &redirect, &pkce::challenge(&verifier), &state);
        (self.0.deps.open)(&url).map_err(|e| Fail::Other(format!("Couldn't open the browser: {e}")))?;
        let code = callback::wait(listener, &state, self.0.deps.sign_in_wait, self.0.api.cancel.clone()).await?;
        self.0.api.exchange(client_id, &code, &redirect, &verifier).await?;
        self.0.more_access.store(false, Ordering::SeqCst);
        let now = self.now().to_string();
        self.0.deps.db.write(|c| crate::db::store::kv_set(c, SIGNED_KEY, &now)).map_err(|e| Fail::Other(e.to_string()))
    }

    // ------------------------------------------------------------ handing over

    /// The sign-in kept here: the Client ID, the refresh token and when it
    /// was made (0 when that wasn't kept). None when signed out, or while
    /// signing in.
    pub fn sign_in_kept(&self) -> Option<(String, String, i64)> {
        if matches!(*self.0.phase.lock(), Phase::SigningIn) || !self.cfg().enabled {
            return None;
        }
        let refresh = self.0.deps.keys.get(api::REFRESH_ACCOUNT).ok().flatten()?.expose().to_string();
        let at = self.0.deps.db.read(|c| crate::db::store::kv_get(c, SIGNED_KEY)).ok().flatten().and_then(|s| s.parse().ok()).unwrap_or(0);
        Some((self.client_id()?, refresh, at))
    }

    /// Leaves the sign-in alone while it's being handed over (`on`), or
    /// goes on. False when a read or sign-in is under way, which would be
    /// using it.
    pub fn hold(&self, on: bool) -> bool {
        let was = self.0.held.swap(on, Ordering::SeqCst);
        if on && !was && self.0.busy.load(Ordering::SeqCst) {
            self.0.held.store(false, Ordering::SeqCst);
            return false;
        }
        true
    }

    /// Takes a sign-in another device made.
    pub fn take_sign_in(&self, client_id: &str, refresh: &str) -> Result<(), AppError> {
        self.set_client_id(Some(client_id))?;
        self.cancel();
        self.0.api.forget()?;
        self.0.deps.keys.set(api::REFRESH_ACCOUNT, &crate::plex::token::Token::new(refresh)?)?;
        *self.0.name.lock() = None;
        self.0.more_access.store(false, Ordering::SeqCst);
        self.set_phase(Phase::Idle);
        Ok(())
    }

    /// Keeps the Client ID the server uses, for signing in again here.
    pub fn know_client_id(&self, id: &str) {
        if self.client_id().is_none()
            && let Err(e) = self.set_client_id(Some(id))
        {
            tracing::debug!("connected account: {}", e.message());
        }
    }

    /// Reads everything and imports it. Returns where it stands after.
    pub async fn read(&self) -> AccountStatus {
        self.run(true).await
    }

    /// A look by itself: only what changed, and everything once a day.
    pub async fn look(&self) -> AccountStatus {
        self.run(false).await
    }

    fn seen(&self) -> Seen {
        // Nothing imported (or it was removed): nothing has been seen.
        if self.last_read().is_none() {
            return Seen::default();
        }
        self.0.deps.db.read(|c| crate::db::store::kv_get(c, SEEN_KEY)).ok().flatten().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    async fn run(&self, all: bool) -> AccountStatus {
        let cfg = self.cfg();
        if cfg.client_id.is_empty() || !cfg.enabled || !self.0.api.signed_in() {
            return self.status();
        }
        let Some(_busy) = self.take_busy() else { return self.status() };
        if self.0.held.load(Ordering::SeqCst) {
            return self.status();
        }
        self.set_phase(Phase::Reading { done: 0, total: 0 });
        let was = self.seen();
        let full = all || self.now() - was.full_at >= FULL_MS;
        let r = match self.fetch(&cfg.client_id, &was, full, cfg.parts).await {
            Ok(Found { parsed, seen, artists, songs_by, whole }) => match self.store(parsed, seen, full, whole.kept(cfg.parts.remove)).await {
                Ok(()) => {
                    if let Some(a) = artists {
                        self.follow(a, &songs_by).await;
                    }
                    Ok(())
                }
                e => e,
            },
            Err(f) => Err(f),
        };
        self.set_phase(match r {
            Ok(()) => Phase::Idle,
            Err(f) => Phase::Failed(f),
        });
        self.status()
    }

    /// A newest-first list of the user's own (liked songs, saved albums), or
    /// None when it's as it was or can't be taken: not allowed, or empty
    /// where there were some before, which is more likely the service than
    /// the user.
    async fn own_list(&self, client_id: &str, path: &str, seen: &mut Option<String>, full: bool) -> Result<Option<api::Items>, Fail> {
        let api = &self.0.api;
        let page = match api.get(client_id, &format!("{}{path}?limit={PAGE}", api.ends.api)).await {
            Ok(p) => p,
            Err(Fail::Forbidden(_)) => {
                self.0.more_access.store(true, Ordering::SeqCst);
                return Ok(None);
            }
            Err(f) => return Err(f),
        };
        let mark = list_mark(&page);
        if !full && mark.is_some() && mark == *seen {
            return Ok(None);
        }
        let items = api.items_from(client_id, page).await?;
        if items.rows.is_empty() && seen.as_deref().is_some_and(|s| !s.starts_with("0|")) {
            tracing::warn!("connected account: {path} came back empty, keeping what was read before");
            return Ok(None);
        }
        *seen = mark;
        Ok(Some(items))
    }

    /// Everything readable that's new since `was` (everything when `full`),
    /// as an import, and what was seen.
    async fn fetch(&self, client_id: &str, was: &Seen, full: bool, parts: Parts) -> Result<Found, Fail> {
        let api = &self.0.api;
        let base = api.ends.api.clone();
        let me = match api.get(client_id, &format!("{base}/me")).await {
            Err(Fail::Forbidden(_)) => {
                return Err(Fail::Refused(
                    "The service didn't let your account use this developer app. In the app's settings on the developer dashboard, add your account under User Management, then try again.".into(),
                ));
            }
            other => other?,
        };
        let my_id = me.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
        *self.0.name.lock() = me.get("display_name").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string).or(Some(my_id.clone()));
        let mut out = Parsed::default();
        let mut songs_by = Default::default();
        let mut whole = Whole::default();
        // Another account: nothing it lacks was taken off it.
        let another = !was.account.is_empty() && was.account != my_id;
        let nothing = Seen::default();
        let (was, full) = if another { (&nothing, true) } else { (was, full) };
        let mut seen = Seen { playlists: Default::default(), full_at: if full { self.now() } else { was.full_at }, account: my_id.clone(), ..was.clone() };
        self.0.more_access.store(false, Ordering::SeqCst);
        if parts.liked
            && let Some(items) = self.own_list(client_id, "/me/tracks", &mut seen.liked, full).await?
        {
            follows::songs_by(&items.rows, &mut songs_by);
            let rows = out.skipped.incomplete_rows;
            out.liked = Some(songs_of(&items.rows, &mut out.skipped));
            // Compared only with the liked songs themselves, not a copy of
            // them in a playlist.
            whole.liked = items.whole && was.liked.is_some() && out.skipped.incomplete_rows == rows;
        }
        let own_likes = !self.0.more_access.load(Ordering::SeqCst);
        if parts.albums
            && let Some(items) = self.own_list(client_id, "/me/albums", &mut seen.albums, full).await?
        {
            out.albums = Some(items.rows.iter().filter_map(album_of).collect());
        }
        let lists = if parts.playlists {
            api.all_items(client_id, &format!("{base}/me/playlists?limit={PAGE}")).await?.rows
        } else {
            seen.playlists = was.playlists.clone();
            Vec::new()
        };
        let total = lists.len() as u64;
        self.set_phase(Phase::Reading { done: 0, total });
        // Playlists with one name are told apart by their order, so they're
        // only ever read together.
        let mut names: std::collections::HashMap<String, u32> = Default::default();
        for pl in &lists {
            if let Some(n) = pl.get("name").and_then(Value::as_str) {
                *names.entry(super::store::name_key(n)).or_default() += 1;
            }
        }
        for (i, pl) in lists.iter().enumerate() {
            let name = pl.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
            let id = pl.get("id").and_then(Value::as_str).filter(|s| !s.is_empty());
            let owner = pl.pointer("/owner/id").and_then(Value::as_str).unwrap_or_default();
            let collaborative = pl.get("collaborative").and_then(Value::as_bool).unwrap_or(false);
            match (name, id) {
                // The liked songs themselves were read.
                (Some(name), Some(_)) if (own_likes || !parts.liked) && super::is_liked_list(name) => {}
                (Some(name), Some(id)) if owner == my_id || collaborative => {
                    let version = pl.get("snapshot_id").and_then(Value::as_str).filter(|s| !s.is_empty()).map(|s| format!("{s}|{name}"));
                    let alone = names.get(&super::store::name_key(name)).is_none_or(|n| *n == 1);
                    if !full && alone && version.is_some() && was.playlists.get(id) == version.as_ref() {
                        seen.playlists.extend(version.map(|v| (id.to_string(), v)));
                        self.set_phase(Phase::Reading { done: i as u64 + 1, total });
                        continue;
                    }
                    let url = format!("{base}/playlists/{}/items?limit={PAGE}&additional_types=track", url_part(id));
                    match api.all_items(client_id, &url).await {
                        Ok(items) => {
                            seen.playlists.extend(version.map(|v| (id.to_string(), v)));
                            follows::songs_by(&items.rows, &mut songs_by);
                            let rows = out.skipped.incomplete_rows;
                            let songs = songs_of(&items.rows, &mut out.skipped);
                            // A song the service dropped leaves an empty row:
                            // the user didn't take that one off.
                            let full_list = items.whole && !another && out.skipped.incomplete_rows == rows;
                            if super::is_liked_list(name) {
                                // The liked songs, copied into a playlist by the user.
                                out.liked.get_or_insert_with(Vec::new).extend(songs);
                                seen.liked = None;
                            } else {
                                if alone && full_list {
                                    whole.playlists.push(super::store::name_key(name));
                                }
                                out.playlists.push(PlaylistIn { name: name.to_string(), songs });
                            }
                        }
                        Err(Fail::Forbidden(_)) => out.skipped.others_playlists += 1,
                        Err(f) => return Err(f),
                    }
                }
                (Some(_), Some(_)) => out.skipped.others_playlists += 1,
                _ => out.skipped.incomplete_rows += 1,
            }
            self.set_phase(Phase::Reading { done: i as u64 + 1, total });
        }
        let artists = if parts.follows { self.followed_artists(client_id).await? } else { None };
        Ok(Found { parsed: out, seen, artists, songs_by, whole })
    }

    /// The artists the account follows, or None when it may not say.
    async fn followed_artists(&self, client_id: &str) -> Result<Option<Vec<follows::Artist>>, Fail> {
        let api = &self.0.api;
        let mut url = format!("{}/me/following?type=artist&limit={PAGE}", api.ends.api);
        let mut out = Vec::new();
        // No one can follow more than a few thousand; a list that never ends stops here.
        for _ in 0..200 {
            let v = match api.get(client_id, &url).await {
                Ok(v) => v,
                Err(Fail::Forbidden(_)) => {
                    self.0.more_access.store(true, Ordering::SeqCst);
                    return Ok(None);
                }
                Err(f) => return Err(f),
            };
            let items = v.pointer("/artists/items").and_then(Value::as_array);
            out.extend(items.into_iter().flatten().filter_map(follows::artist_of));
            match v.pointer("/artists/next").and_then(Value::as_str) {
                Some(n) if !n.is_empty() => url = n.to_string(),
                _ => break,
            }
        }
        Ok(Some(out))
    }

    /// Follows in Platter whoever is new in the account and certain. Stops
    /// at the first failure; the next read goes on from there.
    async fn follow(&self, artists: Vec<follows::Artist>, songs_by: &std::collections::HashMap<String, Vec<String>>) {
        let Some(f) = self.0.follower.lock().clone() else { return };
        // Without knowing who was followed before, someone unfollowed here
        // would be followed again.
        let was = match self.read_known() {
            Ok(w) => w,
            Err(e) => {
                tracing::warn!("connected account: followed artists not read: {}", e.message());
                return;
            }
        };
        if artists.is_empty() && !was.is_empty() {
            return;
        }
        // Whoever isn't on the list now is kept in mind for the same reason.
        let mut known = was.clone();
        for one in known.values_mut() {
            one.away = true;
        }
        for a in &artists {
            let one = known.entry(a.id.clone()).or_default();
            (one.name, one.away) = (a.name.clone(), false);
        }
        let mut asked = 0;
        let new = known.values().any(|o| !o.followed && !o.away);
        let left_out = if new {
            match f.left_out().await {
                Ok(l) => l,
                // Not known now: nobody is followed until it is.
                Err(e) => {
                    tracing::info!("connected account: followed artists wait for Lidarr: {}", e.message());
                    return;
                }
            }
        } else {
            Default::default()
        };
        for a in &artists {
            if self.0.api.cancel.load(Ordering::SeqCst) {
                break;
            }
            let one = known.entry(a.id.clone()).or_default();
            if one.followed {
                continue;
            }
            let songs = songs_by.get(&a.id).cloned().unwrap_or_default();
            let name = a.name.clone();
            let Ok((proven, named)) = self.0.deps.db.read_async(move |c| Ok((follows::proven(c, SOURCE, &name, &songs)?, follows::named(c, &name)?))).await else { break };
            let now = self.now();
            let (mut mbid, mut looked) = (None, a.page.is_none());
            if let Some(page) = &a.page
                && one.looked_at.is_none_or(|t| now - t >= follows::AGAIN_MS)
            {
                if asked >= follows::LOOKUPS {
                    continue;
                }
                asked += 1;
                match f.artist_by_page(page).await {
                    Ok(m) => (mbid, looked) = (m, true),
                    // Busy or offline: they wait, never matched by less.
                    Err(e) => {
                        tracing::info!("connected account: followed artists wait for MusicBrainz: {e:?}");
                        break;
                    }
                }
            }
            if looked {
                one.looked_at = Some(now);
            }
            let artist = match (mbid, proven) {
                (Some(m), p) => follows::sure(f.as_ref(), a, m, p, named, now / 1000).await,
                (None, Some(id)) => crate::social::follows::FollowedArtist { id, title: a.name.clone(), thumb: None, followed_at: now / 1000, just_show: false, mbid: None },
                (None, None) => continue,
            };
            one.left_out = left_out.has(&artist.title, artist.mbid.as_deref());
            if one.left_out {
                continue;
            }
            match f.follow(artist) {
                Ok(took) => one.followed = took,
                Err(e) => {
                    tracing::warn!("connected account: not followed: {e}");
                    break;
                }
            }
        }
        if known != was
            && let Ok(json) = serde_json::to_string(&known)
            && let Err(e) = self.0.deps.db.write(|c| crate::db::store::kv_set(c, follows::KNOWN_KEY, &json))
        {
            tracing::warn!("connected account: followed artists not kept: {e}");
        }
    }

    /// Matches and writes on one blocking thread. Playlists that are gone
    /// from the account stay; ones it still has are brought up to date.
    async fn store(&self, mut parsed: Parsed, seen: Seen, full: bool, whole: Whole) -> Result<(), Fail> {
        let db = self.0.deps.db.clone();
        let now = self.now();
        tokio::task::spawn_blocking(move || -> crate::error::AppResult<()> {
            if !full {
                // The report keeps counting what the skipped playlists left out.
                let before = db.read(|c| super::store::last_skipped(c, SOURCE))?;
                parsed.skipped.podcasts = parsed.skipped.podcasts.max(before.podcasts);
                parsed.skipped.incomplete_rows = parsed.skipped.incomplete_rows.max(before.incomplete_rows);
            }
            let ranks = db.source_ranks();
            let prepared = db.read(|c| super::store::prepare(c, SOURCE, parsed, ranks))?;
            db.write(|c| {
                let was = super::leaving::before(c, SOURCE, &whole.playlists, whole.liked)?;
                super::store::write(c, SOURCE, None, prepared, false, now)?;
                let left = super::leaving::note(c, &was, now)?;
                if left > 0 {
                    tracing::info!(songs = left, "connected account: songs were taken off there");
                }
                Ok(())
            })?;
            let json = serde_json::to_string(&seen).map_err(|e| AppError::Internal(e.to_string()))?;
            db.write(|c| crate::db::store::kv_set(c, SEEN_KEY, &json))?;
            let ranks = db.source_ranks();
            db.write(|c| {
                super::played::keep_up(c, ranks, now);
                Ok(())
            })
        })
        .await
        .map_err(|e| Fail::Other(format!("import task: {e}")))?
        .map_err(|e| Fail::Other(e.to_string()))
    }

    /// Whether a look is due now.
    pub fn due(&self) -> bool {
        let cfg = self.cfg();
        if !cfg.enabled || !cfg.recheck || cfg.client_id.is_empty() || !self.0.api.signed_in() || self.0.busy.load(Ordering::SeqCst) {
            return false;
        }
        let st = self.status();
        if matches!(st.state, State::RateLimited | State::Expired | State::Refused) {
            return false;
        }
        st.last_read.is_none_or(|t| self.now() - t >= LOOK_MS)
    }

    /// Keeps in step while the app runs.
    pub fn spawn_recheck(&self) {
        let me = self.clone();
        tauri::async_runtime::spawn(async move {
            // Not while the app is starting up.
            tokio::time::sleep(Duration::from_secs(120)).await;
            loop {
                if me.due() {
                    me.look().await;
                }
                tokio::time::sleep(CHECK_EVERY).await;
            }
        });
    }
}

/// An id as one path segment.
fn url_part(id: &str) -> String {
    url::form_urlencoded::byte_serialize(id.as_bytes()).collect()
}

/// A song from a track object.
pub fn song_of(t: &Value) -> Option<SongIn> {
    let title = t.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())?;
    let mut artists = artists_of(t);
    let artist = artists.next()?;
    Some(SongIn {
        artist,
        also: artists.collect(),
        title: title.to_string(),
        album: t.pointer("/album/name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
        duration_ms: t.get("duration_ms").and_then(Value::as_u64).filter(|d| *d > 0),
        isrc: t.pointer("/external_ids/isrc").and_then(Value::as_str).and_then(crate::tags::clean_isrc),
        service_id: t.get("uri").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string),
    })
}

/// A saved album's artist and title.
fn album_of(item: &Value) -> Option<super::AlbumIn> {
    let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let a = item.get("album")?;
    let mut artists = artists_of(a);
    Some(super::AlbumIn { artist: artists.next()?, album: text(a.get("name"))?, also: artists.collect() })
}

/// The names a song or album credits, in order.
fn artists_of(v: &Value) -> impl Iterator<Item = String> + '_ {
    let all = v.get("artists").and_then(Value::as_array).into_iter().flatten();
    all.filter_map(|x| x.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
}

/// The songs of a playlist's items. Episodes are counted as podcasts and
/// left out; items with no song are counted as incomplete.
pub fn songs_of(items: &[Value], skipped: &mut super::Skipped) -> Vec<SongIn> {
    let mut out = Vec::new();
    for it in items {
        // `item` is the current name; `track` the older one.
        let t = it.get("item").filter(|v| !v.is_null()).or_else(|| it.get("track").filter(|v| !v.is_null()));
        let Some(t) = t else {
            skipped.incomplete_rows += 1;
            continue;
        };
        if t.get("type").and_then(Value::as_str) == Some("episode") {
            skipped.podcasts += 1;
            continue;
        }
        match song_of(t) {
            Some(s) => out.push(s),
            None => skipped.incomplete_rows += 1,
        }
    }
    out
}
