//! The Bridge's half: holds the account's sign-in, reads it every hour and
//! brings it over with the Bridge's own Plex sign-in and Lidarr.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::{Notify, watch};

use super::{FOLLOW_PREFIX, FoundFollow, Handover, Line, Prefs, Request};
use crate::artistinfo::Fetch;
use crate::artistinfo::http::InfoHttp;
use crate::artistinfo::limit::Limiter;
use crate::artistinfo::musicbrainz::MusicBrainz;
use crate::db::DbHandle;
use crate::db::store::{kv_get, kv_set};
use crate::error::{AppError, AppResult};
use crate::import::account::api::Endpoints;
use crate::import::account::follows::{Follower, LeftOut};
use crate::import::account::{AccountImport, Config, Deps, SOURCE};
use crate::import::bring::{AppGetter, AppServer, Bring, BringDeps, BringStatus, Group, mark_brought, waiting_rows};
use crate::lidarr::waves::Waves;
use crate::lidarr::{ArtistMbid, Lidarr};
use crate::likes::{LikeEvents, LikeRemote, Likes};
use crate::plex::keychain::TokenStore;
use crate::plex::state::EventSink;
use crate::playlists::{PlaylistEvents, PlaylistRemote, Playlists};
use crate::social::follows::FollowedArtist;
use crate::web::Web;

/// The last handover taken.
const TAKEN_KEY: &str = "import.server.taken";
/// "1" while the Bridge keeps the account in step.
const HOLDING_KEY: &str = "import.server.holding";
/// When the sign-in held was made (unix ms).
const SIGNED_KEY: &str = "import.server.signedAt";
/// When it was taken, and when the user last signed out (unix ms, here).
const TAKEN_AT_KEY: &str = "import.server.takenAt";
/// When the settings followed were changed (unix ms, on the device that did).
const PREFS_AT_KEY: &str = "import.server.prefsAt";
const SIGNED_OUT_KEY: &str = "import.server.signedOutAt";
/// A sign-in made this long before a sign-out may still be a newer one, by
/// a device whose clock is behind.
const CLOCK_SLACK_MS: i64 = 60 * 1000;
/// The library is read again before the account when it's older than this.
const LIBRARY_FOR_MS: i64 = 50 * 60 * 1000;
/// Between two rounds: a look at the account when one is due, then what
/// arrived in the library since.
pub const ROUND: Duration = Duration::from_secs(10 * 60);
/// Albums of each kind sent to a device's page. The counts are of all.
pub const PAGE_ALBUMS: usize = 60;
/// Most missing songs sent for one playlist.
const PAGE_SONGS: usize = 500;

pub const TOO_LATE: &str = "That sign-in reached your server too late.";
pub const NO_PLEX: &str = "Platter Bridge isn't signed in to Plex yet.";
pub const OTHER_USER: &str = "Platter Bridge is signed in to Plex as someone else, so your likes and playlists would go to them.";
pub const OTHER_SERVER: &str = "Platter Bridge uses a different Plex server than this device.";
pub const NOT_HERE: &str = "Your server doesn't have your account's sign-in. Sign in again.";

/// Who the Bridge is in Plex.
#[async_trait]
pub trait Who: Send + Sync {
    /// The Plex user its likes and playlists go to.
    async fn user(&self) -> Option<String>;
    /// The connected server's machine id.
    async fn server(&self) -> Option<String>;
}

/// The Bridge's, by its own sign-in.
pub struct PlexWho {
    pub plex: crate::plex::PlexState,
    /// The token its writes go out with.
    pub token: Arc<dyn Fn() -> Option<crate::plex::Token> + Send + Sync>,
}

#[async_trait]
impl Who for PlexWho {
    async fn user(&self) -> Option<String> {
        let token = (self.token)()?;
        self.plex.plex_tv().user(&token).await.ok().map(|u| u.uuid)
    }
    async fn server(&self) -> Option<String> {
        self.plex.machine_id().await
    }
}

pub struct HostDeps {
    pub db: DbHandle,
    pub keys: Arc<dyn TokenStore>,
    pub web: Arc<dyn Web>,
    pub lidarr: Lidarr,
    pub waves: Waves,
    pub likes: Arc<dyn LikeRemote>,
    pub playlists: Arc<dyn PlaylistRemote>,
    pub who: Arc<dyn Who>,
    pub mb: Arc<dyn InfoHttp>,
    pub limiter: Arc<Limiter>,
    /// Unix ms.
    pub clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub ends: Endpoints,
    /// The user lets the Bridge use Lidarr.
    pub lidarr_on: Arc<dyn Fn() -> bool + Send + Sync>,
}

/// Nothing shows the Bridge's own changes; devices read them from Plex.
struct Quiet;

impl EventSink for Quiet {
    fn emit(&self, _: &str, _: Value) {}
}

impl LikeEvents for Quiet {
    fn changed(&self, _: &[String]) {}
    fn error(&self, message: &str) {
        tracing::warn!("The connected account's likes: {message}");
    }
}

impl PlaylistEvents for Quiet {
    fn changed(&self) {}
    fn error(&self, message: &str) {
        tracing::warn!("The connected account's playlists: {message}");
    }
}

/// Follows go to the devices through the shared Lidarr state.
struct ToDevices {
    lidarr: Lidarr,
    db: DbHandle,
    http: Arc<dyn InfoHttp>,
    limiter: Arc<Limiter>,
}

#[async_trait]
impl Follower for ToDevices {
    async fn artist_by_page(&self, page: &str) -> Fetch<String> {
        MusicBrainz { http: self.http.as_ref(), limiter: &self.limiter }.artist_by_page(page).await
    }

    async fn library_mbid(&self, artist_id: &str, name: &str) -> Option<String> {
        crate::radar::bridge::PlanMbids(self.db.clone()).artist_mbid(artist_id, name).await
    }

    fn follow(&self, artist: FollowedArtist) -> AppResult<bool> {
        let key = format!("{FOLLOW_PREFIX}{}", artist.mbid.clone().unwrap_or_else(|| artist.id.clone()));
        let shared = self.lidarr.shared();
        if shared.get::<FoundFollow>(&key).is_none() {
            shared.put(&key, &FoundFollow { artist, taken: false })?;
        }
        Ok(true)
    }

    async fn left_out(&self) -> AppResult<LeftOut> {
        let mut out = LeftOut::default();
        for e in crate::import::bring::blocked(&self.lidarr).await? {
            out.add(&e.foreign_id, &e.artist_name);
        }
        Ok(out)
    }
}

#[derive(Clone)]
pub struct Host {
    db: DbHandle,
    pub account: AccountImport,
    pub bring: Bring,
    likes: Likes,
    playlists: Playlists,
    waves: Waves,
    lidarr: Lidarr,
    lidarr_on: Arc<dyn Fn() -> bool + Send + Sync>,
    who: Arc<dyn Who>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    wake: Arc<Notify>,
    /// The status line changed in a way the devices should hear of now.
    changed: Arc<Notify>,
    said: Arc<Mutex<Option<Line>>>,
    /// One handover or sign-out at a time.
    turn: Arc<tokio::sync::Mutex<()>>,
    /// When the library was last read (unix ms), so a round knows it can match.
    library: Arc<AtomicI64>,
    /// The library has to be read first.
    stale: Arc<Notify>,
}

impl Host {
    pub fn new(d: HostDeps) -> Self {
        let likes = Likes::build(d.db.clone(), d.likes, Arc::new(Quiet), false);
        let playlists = Playlists::build(d.db.clone(), d.playlists, Arc::new(Quiet), false);
        let cfg = d.db.clone();
        let account = AccountImport::new(Deps {
            web: d.web,
            keys: d.keys,
            db: d.db.clone(),
            events: Arc::new(Quiet),
            open: Arc::new(|_: &str| Err("The Bridge has no browser.".into())),
            config: Arc::new(move || Config { enabled: true, ..Config::from_settings(&crate::settings::load(&cfg)) }),
            clock: d.clock.clone(),
            ends: d.ends,
            sign_in_wait: Duration::ZERO,
        });
        account.set_follower(Arc::new(ToDevices { lidarr: d.lidarr.clone(), db: d.db.clone(), http: d.mb, limiter: d.limiter }));
        let bring = Bring::new(BringDeps {
            db: d.db.clone(),
            server: Arc::new(AppServer { likes: likes.clone(), playlists: playlists.clone() }),
            getter: Arc::new(AppGetter { lidarr: d.lidarr.clone(), waves: d.waves.clone() }),
            clock_ms: d.clock.clone(),
        });
        Self {
            db: d.db,
            account,
            bring,
            likes,
            playlists,
            waves: d.waves,
            lidarr: d.lidarr,
            lidarr_on: d.lidarr_on,
            who: d.who,
            clock: d.clock,
            wake: Arc::default(),
            changed: Arc::default(),
            said: Arc::default(),
            turn: Arc::default(),
            library: Arc::default(),
            stale: Arc::default(),
        }
    }

    fn kv(&self, key: &str) -> Option<String> {
        self.db.read(|c| kv_get(c, key)).ok().flatten()
    }

    /// It keeps the account in step.
    pub fn holding(&self) -> bool {
        self.kv(HOLDING_KEY).as_deref() == Some("1")
    }

    /// For the Bridge's status; None when it holds no account.
    pub fn line(&self) -> Option<Line> {
        if !self.holding() {
            return None;
        }
        let st = self.account.status();
        let explicit_ok = crate::settings::load(&self.db).explicit_content == crate::settings::ExplicitContent::Allowed;
        let asks = self.db.read(|c| crate::import::leaving::asks(c, explicit_ok)).map(|a| !a.is_empty()).unwrap_or(false);
        Some(Line { taken: self.kv(TAKEN_KEY).unwrap_or_default(), expired: super::expired(st.state), last_read: st.last_read, asks })
    }

    /// Tell the devices when the line changed. The first read counts, as a
    /// page is waiting for it; later ones go with the next status.
    fn say(&self) {
        let now = self.line();
        let same = |a: &Line, b: &Line| (&a.taken, a.expired, a.asks, a.last_read.is_some()) == (&b.taken, b.expired, b.asks, b.last_read.is_some());
        let mut said = self.said.lock();
        let quiet = match (&*said, &now) {
            (Some(a), Some(b)) => same(a, b),
            (None, None) => true,
            _ => false,
        };
        *said = now;
        if !quiet {
            self.changed.notify_one();
        }
    }

    /// Waits until the devices should hear the status.
    pub async fn news(&self) {
        self.changed.notified().await;
    }

    /// The library was read again: what arrived can be matched.
    pub fn library_read(&self) {
        self.library.store((self.clock)(), Ordering::SeqCst);
        self.wake.notify_one();
    }

    /// Waits until a round needs the library read ([`Self::library_read`]).
    pub async fn wants_library(&self) {
        self.stale.notified().await;
    }

    /// Whether the library is known well enough for a round: read since the
    /// account was taken, as a playlist a device made just before isn't known
    /// till then, and lately when the account is about to be read.
    fn library_known(&self) -> bool {
        let read = self.library.load(Ordering::SeqCst);
        let taken: i64 = self.kv(TAKEN_AT_KEY).and_then(|s| s.parse().ok()).unwrap_or(0);
        read > 0 && read >= taken && (!self.account.due() || (self.clock)() - read < LIBRARY_FOR_MS)
    }

    /// Asking for albums needs Lidarr's setup check, which nothing else may
    /// have run here yet.
    async fn check_lidarr(&self) {
        let st = self.lidarr.status();
        if (self.lidarr_on)() && st.url_set && st.has_key && self.lidarr.last_check().is_none()
            && let Err(e) = self.lidarr.check().await
        {
            tracing::info!("Lidarr's setup check: {}", e.message());
        }
    }

    /// The settings a device sent, changed there at `at`. One that hasn't
    /// heard of a newer change doesn't undo it.
    pub fn set_prefs(&self, p: &Prefs, at: i64) -> AppResult<()> {
        if self.kv(PREFS_AT_KEY).and_then(|s| s.parse::<i64>().ok()).is_some_and(|had| at <= had) {
            return Ok(());
        }
        self.db.write(|c| kv_set(c, PREFS_AT_KEY, &at.to_string()))?;
        let mut s = crate::settings::try_load(&self.db)?;
        if Prefs::of(&s) == *p {
            return Ok(());
        }
        p.put(&mut s);
        crate::settings::save(&self.db, &s)
    }

    /// Answers one request from a device.
    pub async fn answer(&self, ask: Request) -> AppResult<Value> {
        match ask {
            Request::Take { handover } => {
                if !self.take(*handover).await? {
                    return Ok(json!({ "signedOut": true }));
                }
                Ok(json!({ "taken": self.kv(TAKEN_KEY) }))
            }
            // Also when it isn't held: a device may not know whether its
            // handover got here.
            Request::SignOut => {
                self.let_go().await?;
                Ok(json!({}))
            }
            Request::Unknown => Err(AppError::Invalid("Platter Bridge is older than this Platter. Update it.".into())),
            _ if !self.holding() => Err(AppError::Invalid(NOT_HERE.into())),
            Request::View => self.view(None).await,
            Request::Adopt => {
                let st = self.bring.adopt(SOURCE).await?;
                self.wake.notify_one();
                self.view(Some(st)).await
            }
            Request::Get { ask } => {
                if !(self.lidarr_on)() {
                    return Err(AppError::Invalid("Lidarr from anywhere is off. Turn it on in Settings > Bridge.".into()));
                }
                self.check_lidarr().await;
                let st = self.bring.get(ask).await?;
                self.wake.notify_one();
                self.view(Some(st)).await
            }
            Request::Settle { target, remove } => {
                let st = self.bring.settle(target, remove).await?;
                self.likes.replay().await;
                self.playlists.replay().await;
                self.say();
                self.view(Some(st)).await
            }
            Request::Read => {
                let me = self.clone();
                tokio::spawn(async move {
                    me.account.read().await;
                    me.wake.notify_one();
                    // Someone is waiting for it, so not with the next status.
                    *me.said.lock() = me.line();
                    me.changed.notify_one();
                });
                // Long enough for the page to say it's reading.
                tokio::time::sleep(Duration::from_millis(300)).await;
                self.view(None).await
            }
            Request::Stop => {
                self.account.cancel();
                self.view(None).await
            }
            Request::Waiting { playlist_id } => {
                let mut rows = self.db.read_async(move |c| waiting_rows(c, &playlist_id)).await?;
                rows.truncate(PAGE_SONGS);
                serde_json::to_value(rows).map_err(|e| AppError::Internal(e.to_string()))
            }
        }
    }

    /// Signs out here, for good.
    pub async fn let_go(&self) -> AppResult<()> {
        let _one = self.turn.lock().await;
        self.account.sign_out();
        let now = (self.clock)().to_string();
        self.db
            .write_async(move |c| {
                kv_set(c, HOLDING_KEY, "0")?;
                kv_set(c, SIGNED_OUT_KEY, &now)
            })
            .await?;
        tracing::info!("Signed out of the connected account.");
        self.say();
        Ok(())
    }

    /// Takes the sign-in over, unless it's too late, for someone else, or
    /// older than the one held. What the device did already is kept either
    /// way. The same handover again is only confirmed. False when the user
    /// signed out since: that goes for this sign-in too.
    async fn take(&self, h: Handover) -> AppResult<bool> {
        let _one = self.turn.lock().await;
        if self.kv(TAKEN_KEY).as_deref() == Some(h.id.as_str()) {
            return Ok(self.holding());
        }
        let out: i64 = self.kv(SIGNED_OUT_KEY).and_then(|s| s.parse().ok()).unwrap_or(0);
        if out > 0 && h.signed_in_at + CLOCK_SLACK_MS < out {
            return Ok(false);
        }
        if (self.clock)() > h.good_until {
            return Err(AppError::Invalid(TOO_LATE.into()));
        }
        let (Some(user), Some(server)) = (self.who.user().await, self.who.server().await) else {
            return Err(AppError::Network(NO_PLEX.into()));
        };
        if user != h.plex_user {
            return Err(AppError::Invalid(OTHER_USER.into()));
        }
        if server != h.plex_server {
            return Err(AppError::Invalid(OTHER_SERVER.into()));
        }
        self.set_prefs(&h.prefs, h.prefs_at)?;
        // The same sign-in in a new handover comes from a device that went on
        // with it after this went quiet, so its copy is the later one.
        let held: i64 = self.kv(SIGNED_KEY).and_then(|s| s.parse().ok()).unwrap_or(0);
        let newer = !self.holding() || super::expired(self.account.status().state) || h.signed_in_at >= held;
        if newer {
            self.account.take_sign_in(&h.client_id, &h.refresh)?;
        }
        let now = (self.clock)();
        self.db
            .write_async(move |c| {
                let tx = c.transaction()?;
                super::take_kept(&tx, &h.kept)?;
                // Signing in again doesn't start it over.
                if h.kept.brought && !crate::import::bring::is_brought(&tx, SOURCE)? {
                    mark_brought(&tx, SOURCE, now)?;
                }
                if newer {
                    kv_set(&tx, SIGNED_KEY, &h.signed_in_at.to_string())?;
                }
                kv_set(&tx, HOLDING_KEY, "1")?;
                kv_set(&tx, TAKEN_KEY, &h.id)?;
                kv_set(&tx, TAKEN_AT_KEY, &now.to_string())?;
                tx.commit()?;
                Ok(())
            })
            .await?;
        tracing::info!("Keeping the connected account in step from here.");
        self.say();
        self.wake.notify_one();
        Ok(true)
    }

    /// The page for a device: the connection, and what was brought over
    /// with only the first albums of each kind.
    async fn view(&self, st: Option<BringStatus>) -> AppResult<Value> {
        let st = match st {
            Some(s) => s,
            None => self.bring.status().await?,
        };
        let account = serde_json::to_value(self.account.status()).map_err(|e| AppError::Internal(e.to_string()))?;
        let bring = serde_json::to_value(short(st)).map_err(|e| AppError::Internal(e.to_string()))?;
        Ok(json!({ "account": account, "bring": bring, "clientId": self.account.client_id() }))
    }

    /// One round: the account when a look is due, then likes, playlists and
    /// albums for what's in the library now.
    pub async fn round(&self) {
        if !self.holding() {
            return;
        }
        // Without the library nothing would match, and everything would
        // look missing.
        let songs: i64 = self.db.read_async(|c| Ok(c.query_row("SELECT count(*) FROM tracks", [], |r| r.get(0))?)).await.unwrap_or(0);
        if songs == 0 {
            return;
        }
        if !self.library_known() {
            self.stale.notify_one();
            return;
        }
        self.check_lidarr().await;
        if self.account.due() {
            let st = self.account.look().await;
            tracing::info!(state = ?st.state, "Looked at the connected account");
        }
        if self.account.status().last_read.is_none() {
            // Not read here yet, so nothing says which albums still count.
            self.say();
            return;
        }
        self.bring.pass().await;
        self.likes.replay().await;
        self.playlists.replay().await;
        if self.waves.has_queued() {
            self.waves.poke();
        }
        self.say();
    }

    /// Rounds until `stop` turns true.
    pub async fn run(self, mut stop: watch::Receiver<bool>) {
        *self.said.lock() = self.line();
        loop {
            self.round().await;
            tokio::select! {
                _ = stop.changed() => return,
                _ = tokio::time::sleep(ROUND) => {}
                _ = self.wake.notified() => {}
            }
        }
    }
}

/// The first albums of each kind, in their order; the counts stay whole.
fn short(mut st: BringStatus) -> BringStatus {
    use crate::import::bring::AlbumState;
    let mut seen: std::collections::HashMap<(Option<Group>, AlbumState), usize> = Default::default();
    st.albums.retain(|a| {
        let kind = ((a.state == AlbumState::Missing).then_some(a.group), a.state);
        let n = seen.entry(kind).or_default();
        *n += 1;
        *n <= PAGE_ALBUMS
    });
    st
}
