//! `PlexState`: the Tauri-managed owner of sign-in, the selected server, its
//! current connection, health monitoring and the notification socket.
//!
//! Other modules get a ready client with [`PlexState::client`] and can
//! listen to server push events with [`PlexState::subscribe`].

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use serde::Serialize;
use tokio::sync::{Notify, RwLock, broadcast, mpsc, watch};

use super::auth::{self, Pin, PlexTv, PlexUser};
use super::client::PlexClient;
use super::discovery::{
    self, Connection, DiscoveredServer, DiscoveryCache, Probe, RaceConfig, ServerList,
    load_servers,
};
use super::types::ConnectionKind;
use super::health::{HealthAction, HealthMachine, PING_INTERVAL, ProbeOutcome, ScanTracker, server_answered};
use super::identity::ClientIdentity;
use super::keychain::{ACCOUNT_TOKEN, KeyringStore, SERVER_TOKEN, TokenStore};
use super::notifications::{self, PlexEvent};
use super::token::Token;
use super::types::{
    AuthState, AuthStatus, EVENT_AUTH_CHANGED, EVENT_HEALTH_CHANGED, EVENT_TOAST, Health,
    HealthStatus, PinInfo, ServerInfo, Toast,
};
use crate::error::{AppError, AppResult};

/// Where events go. The app uses [`TauriSink`]; tests record them.
pub trait EventSink: Send + Sync {
    fn emit(&self, event: &str, payload: serde_json::Value);
}

struct NoopSink;
impl EventSink for NoopSink {
    fn emit(&self, _: &str, _: serde_json::Value) {}
}

/// Emits through a Tauri `AppHandle`.
pub struct TauriSink(pub tauri::AppHandle);

impl EventSink for TauriSink {
    fn emit(&self, event: &str, payload: serde_json::Value) {
        use tauri::Emitter;
        if let Err(e) = self.0.emit(event, payload) {
            tracing::warn!("emit {event} failed: {e}");
        }
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn spawn<F>(fut: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    tauri::async_runtime::spawn(fut);
}

#[derive(Debug, Clone)]
struct Current {
    server: DiscoveredServer,
    token: Token,
    /// None while no connection answers (offline).
    client: Option<PlexClient>,
}

/// Whether the signed-in account owns the server it uses, or None when
/// signed out. Until the server answers (Plex still being looked for, or
/// out of reach), the server picked last time counts: its owner stays its
/// owner, and someone it's only shared with stays refused.
fn owner_of(s: &Session) -> Option<bool> {
    s.account.as_ref()?;
    if let Some(c) = &s.current {
        return Some(c.server.owned);
    }
    let picked = s.cache.selected.as_deref();
    let owned = picked.and_then(|id| {
        s.servers
            .iter()
            .find(|x| x.machine_id == id)
            .map(|x| x.owned)
            .or_else(|| s.cache.servers.iter().find(|x| x.machine_id == id).map(|x| x.owned))
    });
    Some(owned.unwrap_or(false))
}

#[derive(Debug, Default)]
struct Session {
    account: Option<Token>,
    username: Option<String>,
    /// The account's profile picture as an `/ext/` art path (no token).
    avatar: Option<String>,
    servers: Vec<DiscoveredServer>,
    current: Option<Current>,
    cache: DiscoveryCache,
    /// Plex rejected the saved token; waiting for the user to sign in again.
    reauth: bool,
    /// Which servers have a music library, as looked at while choosing one
    /// after sign-in (by machine id).
    music: std::collections::HashMap<String, bool>,
}

struct Inner {
    data_dir: PathBuf,
    identity: Arc<ClientIdentity>,
    store: Arc<dyn TokenStore>,
    tv: PlexTv,
    probe_http: reqwest::Client,
    race_cfg: RaceConfig,
    sink: Mutex<Arc<dyn EventSink>>,
    session: RwLock<Session>,
    pin_cancel: Mutex<Option<watch::Sender<bool>>>,
    health: Mutex<HealthMachine>,
    last_health: Mutex<Option<Health>>,
    scan: Mutex<ScanTracker>,
    /// Stops the health loop + notification socket of the current server.
    background_stop: Mutex<Option<watch::Sender<bool>>>,
    notif_stop: Mutex<Option<watch::Sender<bool>>>,
    recheck: Notify,
    /// When a reply from the server last asked for a check (see
    /// `should_recheck_on_answer`), so a burst of events asks once.
    answer_recheck_at: Mutex<Option<std::time::Instant>>,
    /// When playback last had the server looked for ([`PlexState::look_again`]).
    looked_again_at: Mutex<Option<std::time::Instant>>,
    events: broadcast::Sender<PlexEvent>,
    /// False while `start` is restoring the saved session; true otherwise.
    restored: watch::Sender<bool>,
    /// False until `start` has read the saved sign-in from the keychain, so
    /// the first auth answer at launch isn't a signed-out one.
    account_read: watch::Sender<bool>,
    /// Go offline: no requests to the server or plex.tv.
    offline: Arc<std::sync::atomic::AtomicBool>,
    /// Clients for the account's other servers (more than one library), by
    /// server tag, with when their connection was picked.
    others: Mutex<std::collections::HashMap<String, (PlexClient, std::time::Instant)>>,
    /// The last answer to whether the account owns the connected server:
    /// 0 not signed in, 1 no (also before the first answer), 2 yes.
    owner: std::sync::atomic::AtomicU8,
    /// What's known about the saved sign-in, as [`SavedSignIn`] (0 unknown,
    /// 1 none, 2 saved).
    saved: std::sync::atomic::AtomicU8,
    /// Read the saved sign-in again when the app comes back or the network
    /// changes, if it couldn't be read at launch. Only on the phone: there
    /// the keychain is shut until the first unlock after a restart, and a
    /// car can start the app before that. A Mac would ask for the login
    /// password each time.
    reread_sign_in: std::sync::atomic::AtomicBool,
    /// The last look for the account's servers got no list at all (plex.tv
    /// didn't answer and none was saved), so nothing will connect.
    no_list: std::sync::atomic::AtomicBool,
    /// Why the last sign-in didn't finish, in plain words, until the next try.
    sign_in_error: Mutex<Option<String>>,
    /// The account's servers have been looked for since signing in (with
    /// or without an answer), so an empty list means something.
    servers_looked: std::sync::atomic::AtomicBool,
    /// Looking at which servers have music right now: nothing to pick yet.
    choosing: std::sync::atomic::AtomicBool,
    /// Whether a first sign-in with several servers picks one by itself
    /// (off on the Bridge, which waits for a computer's choice).
    choose_by_music: std::sync::atomic::AtomicBool,
    /// One look for the servers at a time (Try again, the timer and the
    /// launch restore can overlap), so a slow one never undoes a choice.
    pick_lock: tokio::sync::Mutex<()>,
}

/// What's known about the saved Plex sign-in, without waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SavedSignIn {
    /// Not read yet, or the keychain couldn't be read.
    Unknown,
    /// Nothing saved: signed out.
    None,
    Saved,
}

/// Least time between checks asked for by replies from the server.
const ANSWER_RECHECK_GAP: Duration = Duration::from_secs(5);
/// Least time between looks for the server asked for by playback.
const LOOK_AGAIN_GAP: Duration = Duration::from_secs(5);
/// Longest one health check may take before the loop gives up on it and
/// tries again: a request that never ends must not stop the checks.
const TICK_LIMIT: Duration = Duration::from_secs(120);

/// Longest one server is waited on while looking for the one with music
/// after sign-in; one that takes longer counts as not answering.
const MUSIC_LOOK_LIMIT: Duration = Duration::from_secs(8);

/// Plain words for "plex.tv didn't answer" while starting a sign-in.
const PLEX_TV_UNREACHABLE: &str = "Platter couldn't reach plex.tv. Check that you're online, then try again.";

/// Which server to use after a first sign-in with several, from which have
/// music (`music`, by machine id; servers that didn't answer are left out).
/// The only one with music; of several with music, the only one the
/// account owns; with no music found, the only one it owns or the only one
/// online. Otherwise nobody can tell, so the person picks.
pub fn pick_server(servers: &[DiscoveredServer], music: &std::collections::HashMap<String, bool>) -> Option<String> {
    let online: Vec<&DiscoveredServer> = servers.iter().filter(|x| x.presence).collect();
    let with_music: Vec<&DiscoveredServer> = online.iter().copied().filter(|x| music.get(&x.machine_id) == Some(&true)).collect();
    let only = |list: Vec<&DiscoveredServer>| (list.len() == 1).then(|| list[0].machine_id.clone());
    match with_music.len() {
        1 => only(with_music),
        n if n > 1 => only(with_music.into_iter().filter(|x| x.owned).collect()),
        _ => {
            // Leave out the ones that said they have no music, unless that's all of them.
            let maybe: Vec<&DiscoveredServer> = online.iter().copied().filter(|x| music.get(&x.machine_id) != Some(&false)).collect();
            let from = if maybe.is_empty() { online } else { maybe };
            only(from.iter().copied().filter(|x| x.owned).collect()).or_else(|| only(from.clone()))
        }
    }
}

/// What a sign-in that didn't finish says, in plain words.
fn sign_in_error_text(e: &AppError) -> String {
    match e {
        AppError::Auth(m) if m.contains("expired") || m.contains("timed out") => {
            "The sign-in took too long, so plex.tv closed it. Press Sign in with Plex to start again.".into()
        }
        AppError::Network(_) | AppError::Server(_) => PLEX_TV_UNREACHABLE.into(),
        _ => "The sign-in didn't finish. Press Sign in with Plex to try again.".into(),
    }
}

/// A connection picked for another server is raced again after this.
const OTHER_SERVER_TTL: Duration = Duration::from_secs(10 * 60);

/// Cheap to clone; all clones share state.
#[derive(Clone)]
pub struct PlexState {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for PlexState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlexState")
            .field("data_dir", &self.inner.data_dir)
            .finish_non_exhaustive()
    }
}

impl PlexState {
    /// Production constructor: OS keychain, real plex.tv, client id stored in
    /// `app_data_dir`.
    pub fn new(app_data_dir: PathBuf) -> AppResult<Self> {
        Self::with_parts(
            app_data_dir,
            Arc::new(KeyringStore::new()),
            auth::PLEX_TV,
            RaceConfig::default(),
        )
    }

    /// Injectable constructor (tests).
    pub fn with_parts(
        data_dir: PathBuf,
        store: Arc<dyn TokenStore>,
        plex_tv_base: &str,
        race_cfg: RaceConfig,
    ) -> AppResult<Self> {
        let identity = Arc::new(ClientIdentity::load_or_create(&data_dir)?);
        let tv = PlexTv::with_base(identity.clone(), plex_tv_base)?;
        let probe_http = reqwest::Client::builder()
            .default_headers(identity.headers()?)
            .dns_resolver(super::direct::Resolver::system())
            .connect_timeout(race_cfg.timeout)
            .build()
            .map_err(|e| AppError::Internal(format!("http client: {e}")))?;
        let cache = DiscoveryCache::load(&data_dir);
        let (events, _) = broadcast::channel(256);
        Ok(PlexState {
            inner: Arc::new(Inner {
                data_dir,
                identity,
                store,
                tv,
                probe_http,
                race_cfg,
                sink: Mutex::new(Arc::new(NoopSink)),
                session: RwLock::new(Session {
                    cache,
                    ..Session::default()
                }),
                pin_cancel: Mutex::new(None),
                health: Mutex::new(HealthMachine::new()),
                last_health: Mutex::new(None),
                scan: Mutex::new(ScanTracker::default()),
                background_stop: Mutex::new(None),
                notif_stop: Mutex::new(None),
                recheck: Notify::new(),
                answer_recheck_at: Mutex::new(None),
                looked_again_at: Mutex::new(None),
                events,
                restored: watch::channel(true).0,
                account_read: watch::channel(true).0,
                offline: Arc::default(),
                others: Mutex::new(std::collections::HashMap::new()),
                owner: std::sync::atomic::AtomicU8::new(1),
                saved: std::sync::atomic::AtomicU8::new(0),
                reread_sign_in: std::sync::atomic::AtomicBool::new(cfg!(target_os = "ios")),
                no_list: std::sync::atomic::AtomicBool::new(false),
                sign_in_error: Mutex::new(None),
                servers_looked: std::sync::atomic::AtomicBool::new(false),
                choosing: std::sync::atomic::AtomicBool::new(false),
                choose_by_music: std::sync::atomic::AtomicBool::new(true),
                pick_lock: tokio::sync::Mutex::new(()),
            }),
        })
    }

    /// Off: a first sign-in with several servers waits for a choice instead
    /// of picking the one with music (the Bridge, which follows a computer).
    pub fn set_choose_by_music(&self, on: bool) {
        self.inner.choose_by_music.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn set_event_sink(&self, sink: Arc<dyn EventSink>) {
        *self.inner.sink.lock() = sink;
    }

    /// Call once from Tauri `setup`: wires events to the app and restores
    /// the previous session in the background.
    pub fn start(&self, app: tauri::AppHandle) {
        self.set_event_sink(Arc::new(TauriSink(app)));
        self.restore_in_background();
    }

    /// Restore the saved session on a background task. Until it finishes,
    /// `client_when_ready` callers wait for it.
    fn restore_in_background(&self) {
        self.inner.restored.send_replace(false);
        self.inner.account_read.send_replace(false);
        let me = self.clone();
        spawn(async move {
            if let Err(e) = me.restore().await {
                tracing::warn!(kind = e.kind(), "restoring Plex session failed");
            }
            me.inner.account_read.send_replace(true);
            me.inner.restored.send_replace(true);
        });
    }

    /// [`Self::auth_status`], first waiting (up to `wait`) for the saved
    /// sign-in to be read at launch. Only the keychain read is waited for,
    /// never the network.
    pub async fn auth_status_when_read(&self, wait: Duration) -> AuthStatus {
        let mut rx = self.inner.account_read.subscribe();
        let _ = tokio::time::timeout(wait, rx.wait_for(|done| *done)).await;
        self.auth_status().await
    }

    pub fn identity(&self) -> &Arc<ClientIdentity> {
        &self.inner.identity
    }

    // ---- events -----------------------------------------------------------

    fn emit<T: Serialize>(&self, event: &str, payload: &T) {
        let v = serde_json::to_value(payload).unwrap_or(serde_json::Value::Null);
        let sink = self.inner.sink.lock().clone();
        sink.emit(event, v);
    }

    /// Show a toast in the UI.
    pub fn toast(&self, kind: &str, message: impl Into<String>) {
        self.emit(
            EVENT_TOAST,
            &Toast {
                kind: kind.into(),
                message: message.into(),
            },
        );
    }

    async fn emit_auth(&self) {
        let s = self.auth_status().await;
        self.emit(EVENT_AUTH_CHANGED, &s);
    }

    fn emit_health(&self) {
        let h = self.health();
        let mut last = self.inner.last_health.lock();
        if last.as_ref() != Some(&h) {
            let was_offline = last.as_ref().is_some_and(|p| {
                p.status == HealthStatus::Offline
                    && p.banner
                        .as_ref()
                        .is_some_and(|b| b.kind == "offline" || b.kind == "noInternet")
            });
            let back = was_offline
                && matches!(
                    h.status,
                    HealthStatus::Local | HealthStatus::Remote | HealthStatus::Relay
                );
            // Say each change of state once (not every ping's latency), so
            // the log shows when and why songs could only play from here.
            let said = |x: &Health| (x.status, x.cached_only, x.banner.as_ref().map(|b| b.kind.clone()));
            if last.as_ref().map(said) != Some(said(&h)) {
                tracing::info!(
                    status = ?h.status,
                    cached_only = h.cached_only,
                    files = h.files_available,
                    banner = h.banner.as_ref().map_or("none", |b| b.kind.as_str()),
                    "health changed"
                );
            }
            *last = Some(h.clone());
            drop(last);
            self.emit(EVENT_HEALTH_CHANGED, &h);
            if back {
                self.toast("info", "Your server is back.");
            }
        }
    }

    /// Server push events (library updates, scans, playback) for sync etc.
    pub fn subscribe(&self) -> broadcast::Receiver<PlexEvent> {
        self.inner.events.subscribe()
    }

    // ---- queries ----------------------------------------------------------

    pub async fn auth_status(&self) -> AuthStatus {
        let pending = self.inner.pin_cancel.lock().is_some();
        let s = self.inner.session.read().await;
        if s.account.is_none() {
            let mut st = AuthStatus::signed_out();
            if pending {
                st.state = AuthState::Pending;
            }
            st.reauth_required = s.reauth;
            st.username = if s.reauth { s.username.clone() } else { None };
            st.avatar = if s.reauth { s.avatar.clone() } else { None };
            st.sign_in_error = self.inner.sign_in_error.lock().clone();
            return st;
        }
        let server = s.current.as_ref().map(|c| {
            c.server.info(
                c.client.is_some(),
                c.client.as_ref().and_then(PlexClient::connection),
            )
        });
        // Nothing to connect to: say why, so the app can show what to do
        // instead of an empty library.
        let looked = self.inner.servers_looked.load(std::sync::atomic::Ordering::SeqCst);
        let problem = (looked && s.current.is_none() && s.servers.is_empty() && !pending).then(|| {
            // Go offline never asked plex.tv, so an empty saved list says nothing about the account.
            if self.inner.no_list.load(std::sync::atomic::Ordering::SeqCst) || self.offline_by_choice() { "noServerList" } else { "noServers" }.to_string()
        });
        let choosing = self.inner.choosing.load(std::sync::atomic::Ordering::SeqCst);
        AuthStatus {
            state: AuthState::SignedIn,
            username: s.username.clone(),
            avatar: s.avatar.clone(),
            // A saved server that's still on the list (or the only server)
            // is connected to without asking; while that runs (seconds over
            // a remote connection) there's nothing to pick.
            needs_server_pick: server.is_none()
                && !choosing
                && !s.servers.is_empty()
                && s.servers.len() > 1
                && !s
                    .cache
                    .selected
                    .as_ref()
                    .is_some_and(|id| s.servers.iter().any(|x| &x.machine_id == id)),
            server,
            reauth_required: false,
            problem,
            sign_in_error: None,
        }
    }

    pub async fn servers(&self) -> Vec<ServerInfo> {
        let s = self.inner.session.read().await;
        s.servers
            .iter()
            .map(|srv| {
                let mut info = match &s.current {
                    Some(c) if c.server.machine_id == srv.machine_id => srv.info(
                        c.client.is_some(),
                        c.client.as_ref().and_then(PlexClient::connection),
                    ),
                    _ => srv.info(srv.presence, None),
                };
                info.has_music = s.music.get(&srv.machine_id).copied();
                info
            })
            .collect()
    }

    pub fn health(&self) -> Health {
        self.inner.health.lock().snapshot(now_ms())
    }

    /// Go offline is on.
    pub fn offline_by_choice(&self) -> bool {
        self.inner.offline.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The Go offline switch, for other network users to check.
    pub fn offline_switch(&self) -> Arc<std::sync::atomic::AtomicBool> {
        self.inner.offline.clone()
    }

    /// Go offline on: drop the connection and stop every request to the
    /// server and plex.tv. Off: reconnect as at startup.
    pub fn set_offline_by_choice(&self, on: bool) {
        if self.inner.offline.swap(on, std::sync::atomic::Ordering::SeqCst) == on {
            return;
        }
        self.inner.health.lock().set_offline_by_choice(on);
        self.emit_health();
        let me = self.clone();
        spawn(async move {
            if on {
                if let Some(tx) = me.inner.notif_stop.lock().take() {
                    let _ = tx.send(true);
                }
                if let Some(cur) = me.inner.session.write().await.current.as_mut() {
                    cur.client = None;
                }
                me.emit_auth().await;
                return;
            }
            let (has_server, signed_in) = {
                let s = me.inner.session.read().await;
                (s.current.is_some(), s.account.is_some())
            };
            if has_server {
                // The health loop re-races the server's addresses.
                me.recheck();
            } else if signed_in {
                // Started offline: pick up the server as at startup.
                me.restore_in_background();
            }
        });
    }

    /// A client for the selected server over the current best connection.
    pub async fn client(&self) -> AppResult<PlexClient> {
        if self.offline_by_choice() {
            return Err(AppError::Network("You're offline.".into()));
        }
        let s = self.inner.session.read().await;
        match &s.current {
            Some(Current {
                client: Some(c), ..
            }) => Ok(c.clone()),
            Some(_) => Err(AppError::Network("Your server is offline.".into())),
            // The saved sign-in can't be read until the phone is unlocked:
            // that's a wait, not a sign-out.
            None if s.account.is_none() && self.saved_sign_in() == SavedSignIn::Unknown && self.rereads_sign_in() => {
                Err(AppError::Network("Your server is offline.".into()))
            }
            None if s.account.is_none() => Err(AppError::Auth("Not signed in.".into())),
            // Started with no signal and no server list kept: it's out of
            // reach for now, not a server nobody picked.
            None if self.inner.no_list.load(std::sync::atomic::Ordering::SeqCst) => {
                Err(AppError::Network("Your server is offline.".into()))
            }
            None => Err(AppError::Invalid("No server selected.".into())),
        }
    }

    /// The connected server's tag (`crate::sid`), which its ids carry.
    pub async fn tag(&self) -> Option<String> {
        self.machine_id().await.map(|m| crate::sid::tag(&m))
    }

    /// A client for the server an item id or image path belongs to
    /// (`crate::sid`): the connected server for its own ids and for ids
    /// without a tag, else another of the account's servers.
    pub async fn client_for(&self, id: &str) -> AppResult<PlexClient> {
        match crate::sid::tag_of(id) {
            None => self.client().await,
            Some(t) => self.client_for_tag(t).await,
        }
    }

    /// A client for the account's server with this tag. Another server's
    /// connection is raced the first time (local address first, as for the
    /// connected server) and kept for a while; it never changes the
    /// connected server or its health.
    pub async fn client_for_tag(&self, tag: &str) -> AppResult<PlexClient> {
        let (server, account) = {
            let s = self.inner.session.read().await;
            if s.current.as_ref().is_some_and(|c| crate::sid::tag(&c.server.machine_id) == tag) {
                drop(s);
                return self.client().await;
            }
            let account = s.account.clone();
            let server = s.servers.iter().find(|x| crate::sid::tag(&x.machine_id) == tag).cloned();
            let connected = s.current.is_some();
            drop(s);
            // Nothing connected yet and the sign-in or the server list
            // still to come: out of reach for now, not gone.
            if !connected
                && (account.is_none() || server.is_none())
                && let Err(e @ AppError::Network(_)) = self.client().await
            {
                return Err(e);
            }
            let account = account.ok_or_else(|| AppError::Auth("Not signed in.".into()))?;
            let server = server.ok_or_else(|| AppError::NotFound("That server isn't on your account any more.".into()))?;
            (server, account)
        };
        if self.offline_by_choice() {
            return Err(AppError::Network("You're offline.".into()));
        }
        if let Some((c, at)) = self.inner.others.lock().get(tag)
            && at.elapsed() < OTHER_SERVER_TTL
        {
            return Ok(c.clone());
        }
        let out = discovery::race_detailed(&self.inner.probe_http, &server.connections, Some(&server.machine_id), self.inner.race_cfg).await;
        let Some(p) = out.best else {
            self.inner.others.lock().remove(tag);
            return Err(AppError::Network(format!("{} is offline.", server.name)));
        };
        // A shared server takes its own token from resources; an owned one
        // takes the account's.
        let token = server.access_token.clone().unwrap_or(account);
        let c = PlexClient::new(&p.uri, token, self.inner.identity.clone(), Some(p.kind))?.with_server(&server.machine_id);
        self.inner.others.lock().insert(tag.to_string(), (c.clone(), std::time::Instant::now()));
        Ok(c)
    }

    /// The machine id of the server an item id belongs to (`crate::sid`):
    /// the connected server's for ids without a tag.
    pub async fn machine_id_for(&self, id: &str) -> Option<String> {
        let Some(tag) = crate::sid::tag_of(id) else { return self.machine_id().await };
        let s = self.inner.session.read().await;
        s.current
            .iter()
            .map(|c| &c.server)
            .chain(s.servers.iter())
            .find(|x| crate::sid::tag(&x.machine_id) == tag)
            .map(|x| x.machine_id.clone())
    }

    /// Every server on the account (owned and shared), as plex.tv listed
    /// them, with each one's tag.
    pub async fn account_servers(&self) -> Vec<DiscoveredServer> {
        self.inner.session.read().await.servers.clone()
    }

    /// Ask plex.tv for the account's servers again (someone just shared a
    /// server with this account). A new server joins the list; the
    /// connection race picks its address the first time it's used
    /// ([`Self::client_for_tag`]). The connected server stays as it is.
    pub async fn refresh_servers(&self) -> AppResult<Vec<DiscoveredServer>> {
        if self.offline_by_choice() {
            return Err(AppError::Network("You're offline.".into()));
        }
        let account = self.account_token().await.ok_or_else(|| AppError::Auth("Not signed in.".into()))?;
        let servers = discovery::servers_from_resources(self.inner.tv.resources(&account).await?);
        {
            let mut s = self.inner.session.write().await;
            s.servers = servers.clone();
            s.cache.update_servers(&servers);
            let _ = s.cache.save(&self.inner.data_dir);
        }
        self.emit_auth().await;
        Ok(servers)
    }

    /// The selected server's machine id (names library items in playlist
    /// writes).
    pub async fn machine_id(&self) -> Option<String> {
        let s = self.inner.session.read().await;
        s.current.as_ref().map(|c| c.server.machine_id.clone())
    }

    /// The signed-in account's token (plex.tv calls such as the player
    /// list). Never logged or shown.
    pub async fn account_token(&self) -> Option<Token> {
        self.inner.session.read().await.account.clone()
    }

    /// The signed-in account owns the connected server (only the owner
    /// gets music through Lidarr, and links to Bridges).
    pub async fn owns_current_server(&self) -> bool {
        owner_of(&*self.inner.session.read().await).unwrap_or(false)
    }

    /// The connected server's machine id, the token used for it, and
    /// whether the signed-in account owns it. None when signed out of Plex
    /// or not connected.
    pub async fn current_access(&self) -> Option<(String, Token, bool)> {
        let s = self.inner.session.read().await;
        s.account.as_ref()?;
        let c = s.current.as_ref()?;
        Some((c.server.machine_id.clone(), c.token.clone(), c.server.owned))
    }

    /// The same without waiting, or None when not signed in to Plex. While
    /// the session is being changed, the answer from the last time.
    pub fn owns_current_server_now(&self) -> Option<bool> {
        use std::sync::atomic::Ordering::Relaxed;
        let Ok(s) = self.inner.session.try_read() else {
            return match self.inner.owner.load(Relaxed) {
                0 => None,
                n => Some(n == 2),
            };
        };
        let owns = owner_of(&s);
        self.inner.owner.store(owns.map_or(0, |o| if o { 2 } else { 1 }), Relaxed);
        owns
    }

    /// What's known about the saved sign-in, without waiting (the car asks
    /// from its own thread).
    pub fn saved_sign_in(&self) -> SavedSignIn {
        match self.inner.saved.load(std::sync::atomic::Ordering::SeqCst) {
            1 => SavedSignIn::None,
            2 => SavedSignIn::Saved,
            _ => SavedSignIn::Unknown,
        }
    }

    fn set_saved(&self, saved: SavedSignIn) {
        let n = match saved {
            SavedSignIn::Unknown => 0,
            SavedSignIn::None => 1,
            SavedSignIn::Saved => 2,
        };
        self.inner.saved.store(n, std::sync::atomic::Ordering::SeqCst);
    }

    /// The connected server's own access token and addresses, only when it
    /// isn't the account's sign-in (Plex gives an owned server's as the
    /// account token itself). For handing the Bridge no more than the server.
    pub async fn server_only_access(&self) -> Option<(String, Token, Vec<String>)> {
        let s = self.inner.session.read().await;
        let c = s.current.as_ref()?;
        if s.account.as_ref().is_none_or(|a| a == &c.token) {
            return None;
        }
        let uris = c.server.connections.iter().map(|x| x.uri.clone()).collect();
        Some((c.server.machine_id.clone(), c.token.clone(), uris))
    }

    /// Connect to one server by its addresses and a token for it, with no
    /// plex.tv sign-in (Platter Bridge given a server's own token). Gives
    /// back the server's machine id. The account stays signed out; only
    /// [`Self::client`] and the server's ids work.
    pub async fn connect_direct(&self, machine_id: Option<&str>, uris: &[String], token: Token) -> AppResult<String> {
        let connections: Vec<Connection> = uris
            .iter()
            .filter_map(|u| url::Url::parse(u.trim()).ok())
            .filter(|u| matches!(u.scheme(), "http" | "https"))
            .map(|u| Connection { uri: u.as_str().trim_end_matches('/').to_string(), kind: ConnectionKind::Local })
            .collect();
        if connections.is_empty() {
            return Err(AppError::Invalid("No Plex address to try.".into()));
        }
        let out = discovery::race_detailed(&self.inner.probe_http, &connections, machine_id, self.inner.race_cfg).await;
        let p = out.best.ok_or_else(|| AppError::Network("Your Plex server didn't answer at that address.".into()))?;
        let probe = PlexClient::new(&p.uri, token.clone(), self.inner.identity.clone(), Some(p.kind))?;
        let id = match machine_id {
            Some(m) => m.to_string(),
            None => probe.identity_info().await?.machine_identifier,
        };
        if id.trim().is_empty() {
            return Err(AppError::Decode("Your Plex server didn't say who it is.".into()));
        }
        let client = probe.with_server(&id);
        // A token that isn't for this server is turned away here, not later.
        client.music_sections().await?;
        let server = DiscoveredServer {
            machine_id: id.clone(),
            name: "Plex".into(),
            owned: false,
            presence: true,
            version: p.version.clone(),
            connections,
            access_token: Some(token.clone()),
        };
        let mut s = self.inner.session.write().await;
        s.servers = vec![server.clone()];
        s.current = Some(Current { server, token, client: Some(client) });
        Ok(id)
    }

    /// The plex.tv client (same identity headers as the server client).
    pub fn plex_tv(&self) -> &PlexTv {
        &self.inner.tv
    }

    /// Like `client`, but first waits (up to `wait`) for the saved session to
    /// finish restoring at startup, so early requests such as artwork don't
    /// fail just because they arrived before the keychain was read.
    pub async fn client_when_ready(&self, wait: std::time::Duration) -> AppResult<PlexClient> {
        let mut rx = self.inner.restored.subscribe();
        let _ = tokio::time::timeout(wait, rx.wait_for(|done| *done)).await;
        self.client().await
    }

    /// [`Self::client_for`], first waiting like [`Self::client_when_ready`].
    pub async fn client_for_when_ready(&self, id: &str, wait: std::time::Duration) -> AppResult<PlexClient> {
        let mut rx = self.inner.restored.subscribe();
        let _ = tokio::time::timeout(wait, rx.wait_for(|done| *done)).await;
        self.client_for(id).await
    }

    /// Ask the health loop to ping now (wake from sleep, network change).
    pub fn recheck(&self) {
        self.inner.recheck.notify_one();
    }

    /// Playback lost the server: look for it now, instead of at the next
    /// ping. At most once every [`LOOK_AGAIN_GAP`], however often it's asked.
    pub fn look_again(&self) {
        if self.offline_by_choice() {
            return;
        }
        {
            let mut at = self.inner.looked_again_at.lock();
            if at.is_some_and(|t| t.elapsed() < LOOK_AGAIN_GAP) {
                return;
            }
            *at = Some(std::time::Instant::now());
        }
        let me = self.clone();
        spawn(async move {
            if me.restore_again().await {
                // One start-over at a time, as in `reconnect`.
                if me.inner.restored.send_if_modified(|done| std::mem::replace(done, false)) {
                    me.restore_in_background();
                }
            } else {
                me.recheck();
            }
        });
    }

    /// Given to the selected server's client: any reply from the server
    /// (playback reports, library reads) while health says it can't be
    /// reached asks for a check now. Holds no strong reference.
    fn answer_hook(&self) -> super::client::OnAnswer {
        let weak = Arc::downgrade(&self.inner);
        super::client::OnAnswer(Arc::new(move || {
            if let Some(inner) = weak.upgrade() {
                let me = PlexState { inner };
                if me.should_recheck_on_answer() {
                    me.recheck();
                }
            }
        }))
    }

    /// The server answered something (a notification) while health says it
    /// can't be reached: worth a check now. At most once every few seconds.
    fn should_recheck_on_answer(&self) -> bool {
        if self.offline_by_choice() {
            return false;
        }
        {
            let h = self.inner.health.lock();
            if h.connected() || h.status() == HealthStatus::NoAuth {
                return false;
            }
        }
        let mut at = self.inner.answer_recheck_at.lock();
        if at.is_some_and(|t| t.elapsed() < ANSWER_RECHECK_GAP) {
            return false;
        }
        *at = Some(std::time::Instant::now());
        true
    }

    /// Check again now if the home network was blocked (the window came back
    /// to the front, maybe from System Settings).
    pub fn recheck_if_local_network_blocked(&self) {
        if self.inner.health.lock().local_network_blocked() {
            self.recheck();
        }
    }

    /// Someone pressed Try again: with no server connected yet, ask plex.tv
    /// for the servers again (a list that never came, or servers that were
    /// all off); else check the server now.
    pub async fn check_now(&self) {
        let token = {
            let s = self.inner.session.read().await;
            s.current.is_none().then(|| s.account.clone()).flatten()
        };
        if let Some(token) = token {
            if let Err(e) = self.refresh_and_pick(&token).await {
                tracing::info!(kind = e.kind(), "Try again: still no server list");
            }
            return;
        }
        self.reconnect().await;
        self.recheck();
    }

    /// The computer woke from sleep or its network changed: reopen the
    /// notification socket (it is likely dead) and ping now.
    pub async fn reconnect(&self) {
        let client = self
            .inner
            .session
            .read()
            .await
            .current
            .as_ref()
            .and_then(|c| c.client.clone());
        if let Some(c) = client {
            self.start_notifications(c);
        }
        // The network may still be coming up: the first failed checks don't
        // count as offline (the wake window), and are tried again soon.
        self.inner.health.lock().on_woke(now_ms());
        if self.restore_again().await
            // Only one start-over at a time: the app coming back and the
            // network changing often arrive together.
            && self.inner.restored.send_if_modified(|done| std::mem::replace(done, false))
        {
            tracing::info!("sign-in: starting again (it couldn't be read, or no server list came back)");
            self.restore_in_background();
            return;
        }
        self.recheck();
    }

    /// See `Inner::reread_sign_in`.
    fn rereads_sign_in(&self) -> bool {
        self.inner.reread_sign_in.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether to run the launch restore again: the saved sign-in couldn't
    /// be read (see `reread_sign_in`), or it was read but neither plex.tv
    /// nor the disk had a server list, so nothing would ever connect.
    async fn restore_again(&self) -> bool {
        if !*self.inner.restored.borrow() || self.offline_by_choice() || self.inner.pin_cancel.lock().is_some() {
            return false;
        }
        match self.saved_sign_in() {
            SavedSignIn::Unknown => self.rereads_sign_in(),
            SavedSignIn::Saved => {
                self.inner.no_list.load(std::sync::atomic::Ordering::SeqCst)
                    && self.inner.session.read().await.current.is_none()
            }
            SavedSignIn::None => false,
        }
    }

    /// The computer has no network route at all. Show "You're offline"
    /// right away instead of waiting for the next ping.
    pub fn on_network_lost(&self) {
        self.inner.health.lock().on_no_network();
        self.emit_health();
    }

    /// Result of the music files check (see `crate::monitor`).
    pub fn set_files_available(&self, available: bool) {
        self.inner.health.lock().set_files_available(available);
        self.emit_health();
    }

    pub fn files_available(&self) -> bool {
        self.inner.health.lock().files_available()
    }

    /// The last library sync found no music library on the server.
    pub fn set_no_music_library(&self, none: bool) {
        self.inner.health.lock().set_no_music_library(none);
        self.emit_health();
    }

    pub fn no_music_library(&self) -> bool {
        self.inner.health.lock().no_music_library()
    }

    /// The disk holding the caches is nearly full.
    pub fn set_low_disk(&self, low: bool) {
        self.inner.health.lock().set_low_disk(low);
        self.emit_health();
    }

    /// Only music stored on this computer can play right now.
    pub fn cached_only(&self) -> bool {
        self.inner.health.lock().cached_only()
    }

    /// Connected to the server over any route.
    pub fn connected(&self) -> bool {
        self.inner.health.lock().connected()
    }

    // ---- sign-in ----------------------------------------------------------

    /// Create a PIN, hand the auth URL to `open` (the browser), and poll in
    /// the background. Completion is reported via `auth://changed`.
    pub async fn start_sign_in<F>(&self, open: F) -> AppResult<PinInfo>
    where
        F: FnOnce(&str) -> AppResult<()>,
    {
        self.start_sign_in_with(open, auth::PIN_POLL_INTERVAL, auth::PIN_TIMEOUT)
            .await
    }

    pub async fn start_sign_in_with<F>(
        &self,
        open: F,
        interval: Duration,
        timeout: Duration,
    ) -> AppResult<PinInfo>
    where
        F: FnOnce(&str) -> AppResult<()>,
    {
        self.cancel_sign_in();
        *self.inner.sign_in_error.lock() = None;
        let pin: Pin = self.inner.tv.create_pin().await.map_err(|e| match e {
            AppError::Network(_) | AppError::Server(_) => AppError::Network(PLEX_TV_UNREACHABLE.into()),
            e => e,
        })?;
        let auth_url = self.inner.tv.auth_url(&pin);
        let (tx, rx) = watch::channel(false);
        *self.inner.pin_cancel.lock() = Some(tx);
        let opened = match open(&auth_url) {
            Ok(()) => true,
            Err(e) => {
                // Not fatal: the UI says to open the link by hand.
                tracing::warn!(kind = e.kind(), "could not open the browser");
                false
            }
        };
        self.emit_auth().await;
        let me = self.clone();
        let pin_id = pin.id.clone();
        spawn(async move {
            let result = me.inner.tv.poll_pin(&pin_id, interval, timeout, rx).await;
            *me.inner.pin_cancel.lock() = None;
            match result {
                Ok(token) => {
                    // A server list that didn't come is shown as its own
                    // screen (`problem`), and tried again by itself.
                    if let Err(e) = me.complete_sign_in(token).await {
                        tracing::warn!(kind = e.kind(), "sign-in: finished, but the servers couldn't be loaded");
                    }
                }
                Err(e) if auth::is_cancelled(&e) => {}
                Err(e) => {
                    tracing::info!(kind = e.kind(), "sign-in didn't finish");
                    *me.inner.sign_in_error.lock() = Some(sign_in_error_text(&e));
                }
            }
            me.emit_auth().await;
        });
        Ok(PinInfo {
            code: pin.code,
            auth_url,
            expires_at: pin.expires_at,
            opened,
        })
    }

    pub fn cancel_sign_in(&self) {
        if let Some(tx) = self.inner.pin_cancel.lock().take() {
            let _ = tx.send(true);
        }
    }

    /// Store the token, look up the user and servers, auto-select when
    /// possible.
    pub async fn complete_sign_in(&self, token: Token) -> AppResult<()> {
        self.inner.store.set(ACCOUNT_TOKEN, &token)?;
        self.set_saved(SavedSignIn::Saved);
        let user = self.inner.tv.user(&token).await.ok();
        {
            let mut s = self.inner.session.write().await;
            s.account = Some(token.clone());
            s.username = user.as_ref().map(PlexUser::display_name);
            s.avatar = user.as_ref().and_then(PlexUser::avatar_art_path);
            s.reauth = false;
        }
        self.refresh_and_pick(&token).await
    }

    /// Restore a session from the keychain (app start).
    pub async fn restore(&self) -> AppResult<AuthStatus> {
        let saved = self.inner.store.get(ACCOUNT_TOKEN);
        if let Err(e) = &saved {
            // Not "signed out": the sign-in may well be there (a phone still
            // locked since it restarted). Say so, and try again later.
            tracing::warn!(kind = e.kind(), "sign-in: the keychain couldn't be read");
        }
        let saved = saved?;
        self.set_saved(if saved.is_some() { SavedSignIn::Saved } else { SavedSignIn::None });
        let Some(token) = saved else {
            self.inner.account_read.send_replace(true);
            self.emit_auth().await;
            self.emit_health();
            return Ok(self.auth_status().await);
        };
        {
            let mut s = self.inner.session.write().await;
            s.account = Some(token.clone());
        }
        self.inner.account_read.send_replace(true);
        // Username is cosmetic; don't block on it.
        let me = self.clone();
        let t2 = token.clone();
        let offline = self.offline_by_choice();
        spawn(async move {
            if offline {
                return;
            }
            if let Ok(u) = me.inner.tv.user(&t2).await {
                {
                    let mut s = me.inner.session.write().await;
                    s.username = Some(u.display_name());
                    s.avatar = u.avatar_art_path();
                }
                me.emit_auth().await;
            }
        });
        self.refresh_and_pick(&token).await?;
        Ok(self.auth_status().await)
    }

    async fn refresh_and_pick(&self, token: &Token) -> AppResult<()> {
        let _one = self.inner.pick_lock.lock().await;
        let cache = self.inner.session.read().await.cache.clone();
        // Go offline: the saved server list, without asking plex.tv.
        let loaded = if self.offline_by_choice() {
            Ok(ServerList {
                servers: cache.servers.iter().map(super::discovery::CachedServer::to_discovered).collect(),
                from_cache: true,
            })
        } else {
            load_servers(&self.inner.tv, token, &cache).await
        };
        self.inner.no_list.store(loaded.as_ref().is_err_and(|e| !matches!(e, AppError::Auth(_))), std::sync::atomic::Ordering::SeqCst);
        let list = match loaded {
            Ok(l) => l,
            Err(AppError::Auth(_)) => {
                self.expire_session().await;
                return Err(AppError::Auth("Please sign in again.".into()));
            }
            Err(e) => {
                self.inner.servers_looked.store(true, std::sync::atomic::Ordering::SeqCst);
                self.emit_auth().await;
                return Err(e);
            }
        };
        let ServerList {
            servers,
            from_cache,
        } = list;
        let previous = cache.selected.clone();
        {
            let mut s = self.inner.session.write().await;
            s.servers = servers.clone();
            if !from_cache {
                s.cache.update_servers(&servers);
                let _ = s.cache.save(&self.inner.data_dir);
            }
        }
        self.inner.servers_looked.store(true, std::sync::atomic::Ordering::SeqCst);
        let pick = match &previous {
            Some(id) if servers.iter().any(|x| &x.machine_id == id) => Some(id.clone()),
            Some(_) if !from_cache => {
                // The last server is gone from this account.
                let mut h = self.inner.health.lock();
                h.on_server_selected("", None);
                h.on_access_removed();
                drop(h);
                self.emit_health();
                if servers.len() == 1 {
                    // Switching straight to the only other server clears
                    // the banner, so say it once.
                    self.toast("info", "You no longer have access to this server.");
                    Some(servers[0].machine_id.clone())
                } else {
                    None
                }
            }
            _ if servers.len() == 1 => Some(servers[0].machine_id.clone()),
            // Several and none chosen yet (a first sign-in): pick the one
            // with the music instead of asking, when that settles it.
            None if !from_cache && !self.offline_by_choice() && self.inner.choose_by_music.load(std::sync::atomic::Ordering::SeqCst) => {
                self.choose_by_music(&servers, token).await
            }
            _ => None,
        };
        match pick {
            Some(id) => self.select_server(&id).await,
            None => {
                self.emit_auth().await;
                Ok(())
            }
        }
    }

    /// Look at which of the account's servers have a music library (all at
    /// once, each for at most [`MUSIC_LOOK_LIMIT`]), keep the answers for the
    /// server list, and say which one to use, if the answers settle it.
    async fn choose_by_music(&self, servers: &[DiscoveredServer], account: &Token) -> Option<String> {
        self.inner.choosing.store(true, std::sync::atomic::Ordering::SeqCst);
        let pick = self.look_for_music(servers, account).await;
        self.inner.choosing.store(false, std::sync::atomic::Ordering::SeqCst);
        // Someone chose while it looked (the list can show meanwhile): theirs stands.
        let s = self.inner.session.read().await;
        if s.current.is_some() || s.cache.selected.is_some() {
            return None;
        }
        pick
    }

    async fn look_for_music(&self, servers: &[DiscoveredServer], account: &Token) -> Option<String> {
        let looks = servers.iter().filter(|x| x.presence).map(|srv| async move {
            let found = tokio::time::timeout(MUSIC_LOOK_LIMIT, self.has_music(srv, account)).await.ok().flatten();
            (srv.machine_id.clone(), found)
        });
        let found: std::collections::HashMap<String, bool> = futures::future::join_all(looks)
            .await
            .into_iter()
            .filter_map(|(id, f)| f.map(|f| (id, f)))
            .collect();
        let pick = pick_server(servers, &found);
        tracing::info!(
            servers = servers.len(),
            with_music = found.values().filter(|m| **m).count(),
            picked = pick.is_some(),
            "sign-in: looked for the server with the music"
        );
        self.inner.session.write().await.music = found;
        pick
    }

    /// Whether a server has a music library: `None` when it couldn't be
    /// reached or didn't answer.
    async fn has_music(&self, server: &DiscoveredServer, account: &Token) -> Option<bool> {
        let probe = self.race_among(server, &server.connections, false).await?;
        let token = server.access_token.clone().unwrap_or_else(|| account.clone());
        let client = PlexClient::new(&probe.uri, token, self.inner.identity.clone(), Some(probe.kind))
            .ok()?
            .with_server(&server.machine_id);
        client.music_sections().await.ok().map(|m| !m.is_empty())
    }

    pub async fn sign_out(&self) -> AppResult<()> {
        self.cancel_sign_in();
        self.sign_out_inner("").await;
        Ok(())
    }

    async fn sign_out_inner(&self, reason: &str) {
        self.stop_background();
        self.inner.servers_looked.store(false, std::sync::atomic::Ordering::SeqCst);
        let _ = self.inner.store.delete(ACCOUNT_TOKEN);
        let _ = self.inner.store.delete(SERVER_TOKEN);
        self.set_saved(SavedSignIn::None);
        {
            let mut s = self.inner.session.write().await;
            s.account = None;
            s.username = None;
            s.avatar = None;
            s.servers.clear();
            s.current = None;
            s.reauth = false;
        }
        *self.inner.scan.lock() = ScanTracker::default();
        self.inner.health.lock().on_signed_out();
        if !reason.is_empty() {
            self.toast("error", reason);
        }
        self.emit_auth().await;
        self.emit_health();
    }

    /// Plex rejected the saved token (expired or revoked). Forget it, stop
    /// talking to the server, and keep the app open so cached music still
    /// plays; the UI shows "Please sign in again" with a sign-in button.
    async fn expire_session(&self) {
        self.stop_background();
        let _ = self.inner.store.delete(ACCOUNT_TOKEN);
        let _ = self.inner.store.delete(SERVER_TOKEN);
        self.set_saved(SavedSignIn::None);
        {
            let mut s = self.inner.session.write().await;
            s.account = None;
            s.current = None;
            s.reauth = true;
        }
        *self.inner.scan.lock() = ScanTracker::default();
        self.inner.health.lock().on_token_rejected();
        self.emit_auth().await;
        self.emit_health();
    }

    // ---- server selection + connection ------------------------------------

    fn server_token(&self, server: &DiscoveredServer, account: &Token) -> Token {
        if let Some(t) = &server.access_token {
            return t.clone();
        }
        match self.inner.store.get(SERVER_TOKEN) {
            Ok(Some(t)) => t,
            _ => account.clone(),
        }
    }

    async fn race_server(&self, server: &DiscoveredServer) -> Option<Probe> {
        let connections = match discovery::dev_override() {
            Some(c) => vec![c],
            None => server.connections.clone(),
        };
        self.race_among(server, &connections, true).await
    }

    /// [`Self::race_server`] over only these of the server's connections.
    /// `judge_blocked`: whether the outcome may say the home network is
    /// blocked (not for the home-only tries while away, where a missing
    /// home network fails just as fast).
    async fn race_among(&self, server: &DiscoveredServer, connections: &[Connection], judge_blocked: bool) -> Option<Probe> {
        let out = discovery::race_detailed(
            &self.inner.probe_http,
            connections,
            Some(&server.machine_id),
            self.inner.race_cfg,
        )
        .await;
        // Only macOS asks each app for home network access; elsewhere an
        // instant "no route" is a real network problem.
        let blocked = cfg!(target_os = "macos") && out.local_refused;
        if blocked {
            tracing::warn!(
                fallback = ?out.best.as_ref().map(|p| p.kind),
                "the system refused every local address: Local Network access is likely off"
            );
        }
        if judge_blocked {
            self.inner.health.lock().set_local_network_blocked(blocked);
        }
        out.best
    }

    /// Pick a server and connect over its best connection.
    pub async fn select_server(&self, machine_id: &str) -> AppResult<()> {
        let (server, account) = {
            let s = self.inner.session.read().await;
            let account = s
                .account
                .clone()
                .ok_or_else(|| AppError::Auth("Not signed in.".into()))?;
            let server = s
                .servers
                .iter()
                .find(|x| x.machine_id == machine_id)
                .cloned()
                .ok_or_else(|| AppError::NotFound(format!("server {machine_id}")))?;
            (server, account)
        };
        self.stop_background();
        let token = self.server_token(&server, &account);
        // The token stays in memory for this run either way; a keychain
        // that won't take it only matters at the next start, so say so.
        let kept = if token != account {
            self.inner.store.set(SERVER_TOKEN, &token)
        } else {
            self.inner.store.delete(SERVER_TOKEN)
        };
        let mut not_saved = false;
        if let Err(e) = kept {
            tracing::warn!(kind = e.kind(), "server sign-in not saved to the keychain");
            not_saved = true;
        }
        self.inner
            .health
            .lock()
            .on_server_selected(&server.name, server.version.clone());
        let probe = if self.offline_by_choice() { None } else { self.race_server(&server).await };
        let client = match &probe {
            Some(p) => Some(PlexClient::new(
                &p.uri,
                token.clone(),
                self.inner.identity.clone(),
                Some(p.kind),
            )?.with_server(&server.machine_id).on_answer(self.answer_hook())),
            None => None,
        };
        {
            let mut s = self.inner.session.write().await;
            s.current = Some(Current {
                server: server.clone(),
                token,
                client: client.clone(),
            });
            s.cache.selected = Some(server.machine_id.clone());
            if let Some(p) = &probe {
                s.cache.record_winner(&server.machine_id, p);
            }
            if let Err(e) = s.cache.save(&self.inner.data_dir) {
                tracing::warn!("server choice not saved: {e}");
                not_saved = true;
            }
        }
        if not_saved {
            self.toast(
                "error",
                format!(
                    "Platter couldn't save your choice of {} on this computer. It works for now, but you may need to choose it again after a restart.",
                    server.name
                ),
            );
        }
        match &probe {
            Some(p) => {
                self.inner.health.lock().on_probe(
                    ProbeOutcome::Ok {
                        connection: p.kind,
                        latency_ms: p.latency.as_millis().min(u32::MAX as u128) as u32,
                        version: p.version.clone(),
                    },
                    now_ms(),
                );
            }
            None => {
                // Only a guess at this point; the health loop's re-race
                // checks plex.tv too.
                self.inner.health.lock().on_rediscover_failed(now_ms(), true)
            }
        }
        self.emit_auth().await;
        self.emit_health();
        if let Some(c) = client {
            self.start_notifications(c.clone());
            let me = self.clone();
            let mid = server.machine_id.clone();
            spawn(async move { me.check_library_settings(&mid, &c).await });
        }
        self.start_health_loop();
        Ok(())
    }

    /// Spec 02 "Library settings check": warn once per server if local
    /// metadata preference is off, or if there is no music library.
    async fn check_library_settings(&self, machine_id: &str, client: &PlexClient) {
        if self
            .inner
            .session
            .read()
            .await
            .cache
            .settings_checked
            .iter()
            .any(|m| m == machine_id)
        {
            return;
        }
        let Ok(sections) = client.music_sections().await else {
            return;
        };
        // An empty list is reported by the library sync as a banner.
        for sec in &sections {
            let Ok(prefs) = client.section_prefs(&sec.id).await else {
                return;
            };
            if prefs.respect_tags == Some(false) {
                self.toast(
                    "info",
                    format!(
                        "“{}” isn't set to prefer local metadata, so Plex may replace your tags. Turn on “Prefer local metadata” in the library's advanced settings.",
                        sec.title
                    ),
                );
            }
        }
        let mut s = self.inner.session.write().await;
        s.cache.settings_checked.push(machine_id.to_string());
        let _ = s.cache.save(&self.inner.data_dir);
    }

    // ---- background: health loop + notifications ---------------------------

    fn stop_background(&self) {
        self.inner.others.lock().clear();
        if let Some(tx) = self.inner.background_stop.lock().take() {
            let _ = tx.send(true);
        }
        if let Some(tx) = self.inner.notif_stop.lock().take() {
            let _ = tx.send(true);
        }
    }

    fn start_notifications(&self, client: PlexClient) {
        if let Some(tx) = self.inner.notif_stop.lock().take() {
            let _ = tx.send(true);
        }
        let (stop_tx, stop_rx) = watch::channel(false);
        *self.inner.notif_stop.lock() = Some(stop_tx);
        let (tx, mut rx) = mpsc::channel(64);
        let named = client.clone();
        spawn(notifications::run(client, tx, stop_rx));
        let me = self.clone();
        spawn(async move {
            while let Some(mut ev) = rx.recv().await {
                // Item ids carry the server's tag like everything else.
                match &mut ev {
                    PlexEvent::LibraryUpdate { item_id: Some(id), .. }
                    | PlexEvent::Playing { rating_key: Some(id), .. } => *id = named.qualify(id),
                    _ => {}
                }
                me.on_plex_event(&ev);
                let _ = me.inner.events.send(ev);
            }
        });
    }

    fn on_plex_event(&self, ev: &PlexEvent) {
        let now = now_ms();
        // The server just said something, so it can be reached: check now
        // rather than at the next ping if health still says it can't.
        if !matches!(ev, PlexEvent::Disconnected | PlexEvent::Shutdown) && self.should_recheck_on_answer() {
            self.recheck();
        }
        let scan = {
            let mut t = self.inner.scan.lock();
            t.on_event(ev).then(|| t.progress())
        };
        if let Some(scan) = scan {
            self.inner.health.lock().on_scan(scan);
            self.emit_health();
        }
        match ev {
            PlexEvent::UpdateState { state } => {
                let installing = matches!(state.as_str(), "installing" | "updating");
                self.inner.health.lock().on_update_state(installing, now);
                self.emit_health();
            }
            PlexEvent::Shutdown => {
                self.inner.health.lock().on_shutdown_notice(now);
                self.recheck();
            }
            PlexEvent::Disconnected => self.recheck(),
            _ => {}
        }
    }

    fn start_health_loop(&self) {
        let (stop_tx, mut stop_rx) = watch::channel(false);
        if let Some(old) = self.inner.background_stop.lock().replace(stop_tx) {
            let _ = old.send(true);
        }
        let me = self.clone();
        spawn(async move {
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(PING_INTERVAL) => {}
                    _ = me.inner.recheck.notified() => {}
                    changed = stop_rx.changed() => {
                        if changed.is_err() || *stop_rx.borrow() { return; }
                    }
                }
                if *stop_rx.borrow() {
                    return;
                }
                // A check that hangs or panics must not end the checks: the
                // app would then stay offline with the server back.
                use futures::FutureExt;
                match tokio::time::timeout(TICK_LIMIT, std::panic::AssertUnwindSafe(me.health_tick()).catch_unwind()).await {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) => tracing::warn!("server check failed unexpectedly; trying again at the next one"),
                    Err(_) => tracing::warn!("server check took too long; trying again at the next one"),
                }
            }
        });
    }

    /// One ping of the current connection. A reply that couldn't be read
    /// (see [`server_answered`]) still means the server is there.
    pub(crate) async fn ping(client: &PlexClient) -> ProbeOutcome {
        let started = tokio::time::Instant::now();
        match client.identity_info().await {
            Err(e) if server_answered(&e) => tracing::info!(kind = e.kind(), "server check: the server answered, but its reply couldn't be read"),
            Err(e) => return ProbeOutcome::from_error(&e),
            Ok(_) => {}
        }
        let latency_ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
        // `/identity` ignores the token; `/` checks it.
        let version = match client.root().await {
            Ok(root) => root.version,
            Err(e) if server_answered(&e) => {
                tracing::info!(kind = e.kind(), "server check: the server answered, but its reply couldn't be read");
                None
            }
            Err(e) => return ProbeOutcome::from_error(&e),
        };
        ProbeOutcome::Ok {
            connection: client.connection().unwrap_or(super::types::ConnectionKind::Remote),
            latency_ms,
            version,
        }
    }

    /// One health check: ping, then act on the machine's decision.
    pub async fn health_tick(&self) {
        if self.offline_by_choice() {
            return;
        }
        let current = self.inner.session.read().await.current.clone();
        let Some(current) = current else { return };
        let outcome = match &current.client {
            Some(c) => Self::ping(c).await,
            None => ProbeOutcome::Unreachable,
        };
        let action = self.inner.health.lock().on_probe(outcome, now_ms());
        match action {
            // Playing over remote or relay because macOS blocked the home
            // network: race again each tick, so turning access on in System
            // Settings moves back to the local connection by itself.
            HealthAction::None if self.inner.health.lock().retry_local() => self.rediscover(current).await,
            // Over remote or relay with a home address on file (after a wake
            // the remote route can win the race before the home network is
            // up): try home now and then, and move back when it answers.
            HealthAction::None if self.local_try_due(&current) => self.try_local(current).await,
            HealthAction::None => {}
            HealthAction::SignInRequired => {
                self.expire_session().await;
                return;
            }
            HealthAction::Rediscover => self.rediscover(current).await,
        }
        self.emit_health();
    }

    fn local_try_due(&self, current: &Current) -> bool {
        let has_local = discovery::dev_override().is_none()
            && current.server.connections.iter().any(|c| c.kind == ConnectionKind::Local);
        self.inner.health.lock().local_try_due(now_ms(), has_local)
    }

    /// Race only the home addresses, and switch to the one that answers.
    /// The remote connection in use is kept when none does.
    async fn try_local(&self, current: Current) {
        let locals: Vec<Connection> = current
            .server
            .connections
            .iter()
            .filter(|c| c.kind == ConnectionKind::Local)
            .cloned()
            .collect();
        match self.race_among(&current.server, &locals, false).await {
            Some(p) if p.kind == ConnectionKind::Local => {
                tracing::info!("server check: the home address answers again; moving back to it");
                let server = current.server.clone();
                self.adopt(&current, &server, p).await;
            }
            _ => self.inner.health.lock().on_local_missed(now_ms()),
        }
    }

    /// Re-fetch the server's addresses from plex.tv (falling back to the
    /// cache) and re-race them.
    async fn rediscover(&self, current: Current) {
        let account = self.inner.session.read().await.account.clone();
        let mut server = current.server.clone();
        // Whether plex.tv answered: if neither it nor the server does, this
        // computer is the one that's offline.
        let mut internet = false;
        if let Some(account) = &account {
            let cache = self.inner.session.read().await.cache.clone();
            match load_servers(&self.inner.tv, account, &cache).await {
                Ok(list) => {
                    internet = !list.from_cache;
                    match list
                        .servers
                        .iter()
                        .find(|s| s.machine_id == server.machine_id)
                    {
                        Some(fresh) => {
                            server.connections = fresh.connections.clone();
                            let mut s = self.inner.session.write().await;
                            s.servers = list.servers.clone();
                            if !list.from_cache {
                                s.cache.update_servers(&list.servers);
                            }
                        }
                        None if !list.from_cache => {
                            self.inner.health.lock().on_access_removed();
                            let mut s = self.inner.session.write().await;
                            s.servers = list.servers;
                            s.current = None;
                            drop(s);
                            self.stop_background();
                            self.emit_auth().await;
                            return;
                        }
                        None => {}
                    }
                }
                Err(AppError::Auth(_)) => {
                    self.expire_session().await;
                    return;
                }
                Err(_) => {}
            }
        }
        match self.race_server(&server).await {
            Some(p) => self.adopt(&current, &server, p).await,
            None if self.inner.health.lock().in_wake_grace(now_ms()) => {
                // Just woke: keep the connection and the state, try again soon.
                tracing::info!(plex_tv = internet, "server check: no answer yet after waking; trying again in a few seconds");
                let me = self.clone();
                spawn(async move {
                    tokio::time::sleep(super::health::WAKE_RETRY).await;
                    me.recheck();
                });
            }
            None => {
                tracing::info!(
                    connections = server.connections.len(),
                    plex_tv = internet,
                    "server check: none of the server's connections answered"
                );
                {
                    let mut s = self.inner.session.write().await;
                    if let Some(cur) = &mut s.current {
                        cur.client = None;
                    }
                }
                self.inner
                    .health
                    .lock()
                    .on_rediscover_failed(now_ms(), internet);
            }
        }
    }

    /// Use the connection a race picked from now on.
    async fn adopt(&self, current: &Current, server: &DiscoveredServer, p: Probe) {
        let client = match PlexClient::new(&p.uri, current.token.clone(), self.inner.identity.clone(), Some(p.kind)) {
            Ok(c) => c.with_server(&server.machine_id).on_answer(self.answer_hook()),
            Err(_) => return,
        };
        let changed = current
            .client
            .as_ref()
            .map(|c| c.base_url().as_str().to_string())
            != Some(client.base_url().as_str().to_string());
        {
            let mut s = self.inner.session.write().await;
            // Signed out or switched servers while the race ran: not ours.
            match &mut s.current {
                Some(cur) if cur.server.machine_id == server.machine_id => {
                    cur.server.connections = server.connections.clone();
                    cur.client = Some(client.clone());
                }
                _ => return,
            }
            s.cache.record_winner(&server.machine_id, &p);
            let _ = s.cache.save(&self.inner.data_dir);
        }
        self.inner.health.lock().on_probe(
            ProbeOutcome::Ok {
                connection: p.kind,
                latency_ms: p.latency.as_millis().min(u32::MAX as u128) as u32,
                version: p.version.clone(),
            },
            now_ms(),
        );
        if changed {
            self.start_notifications(client);
            self.emit_auth().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plex::keychain::MemoryStore;
    use crate::plex::types::{ConnectionKind, HealthStatus};
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const ACCT: &str = "account-secret-token";

    #[derive(Default)]
    struct Recorder(Mutex<Vec<(String, serde_json::Value)>>);
    impl EventSink for Recorder {
        fn emit(&self, event: &str, payload: serde_json::Value) {
            self.0.lock().push((event.to_string(), payload));
        }
    }
    impl Recorder {
        fn names(&self) -> Vec<String> {
            self.0.lock().iter().map(|(n, _)| n.clone()).collect()
        }
        fn toasts(&self) -> Vec<String> {
            self.0
                .lock()
                .iter()
                .filter(|(n, _)| n == EVENT_TOAST)
                .map(|(_, v)| v["message"].as_str().unwrap_or("").to_string())
                .collect()
        }
        fn all_text(&self) -> String {
            format!("{:?}", self.0.lock())
        }
    }

    fn cfg() -> RaceConfig {
        // Every server here is on 127.0.0.1 and either answers or refuses at
        // once, so the timeout only decides when a loaded machine's slow
        // answer is taken as "unreachable", which these tests never want.
        RaceConfig {
            timeout: Duration::from_secs(5),
            grace: Duration::from_millis(100),
        }
    }

    async fn pms(machine: &str, respect_tags: bool) -> MockServer {
        // Not pooled: dropping it really stops the listener.
        pms_on(MockServer::builder().start().await, machine, respect_tags).await
    }

    /// [`pms`] on a server already started (on a chosen port).
    async fn pms_on(s: MockServer, machine: &str, respect_tags: bool) -> MockServer {
        Mock::given(method("GET"))
            .and(path("/identity"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {"machineIdentifier": machine, "version": "1.43.4"}
            })))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/"))
            .and(header("x-plex-token", ACCT))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {"machineIdentifier": machine, "version": "1.43.4", "myPlexSubscription": true}
            })))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/library/sections"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {"Directory": [{"key": "3", "type": "artist", "title": "Music"}]}
            })))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/library/sections/3/prefs"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {"Setting": [{"id": "respectTags", "value": respect_tags}]}
            })))
            .mount(&s)
            .await;
        s
    }

    fn resource(machine: &str, uri: &str) -> serde_json::Value {
        serde_json::json!({
            "name": "Home", "product": "Plex Media Server", "productVersion": "1.43.4",
            "clientIdentifier": machine, "provides": "server", "owned": true, "presence": true,
            "accessToken": ACCT,
            "connections": [{"protocol": "http", "uri": uri, "local": true, "relay": false}]
        })
    }

    async fn plex_tv(resources: serde_json::Value) -> MockServer {
        // Not pooled, so a test can take plex.tv down by dropping it.
        let tv = MockServer::builder().start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/pins"))
            .respond_with(ResponseTemplate::new(201).set_body_json(
                serde_json::json!({"id": 1, "code": "CODE", "expiresAt": "2026-10-13T12:00:00Z"}),
            ))
            .mount(&tv)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/pins/1"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"id": 1, "code": "CODE", "authToken": ACCT})),
            )
            .mount(&tv)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/user"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"username": "listener", "thumb": "https://plex.tv/users/abc/avatar?c=7"})),
            )
            .mount(&tv)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/resources"))
            .respond_with(ResponseTemplate::new(200).set_body_json(resources))
            .mount(&tv)
            .await;
        tv
    }

    fn state(
        dir: &std::path::Path,
        tv: &str,
        store: Arc<MemoryStore>,
    ) -> (PlexState, Arc<Recorder>) {
        let st = PlexState::with_parts(dir.to_path_buf(), store, tv, cfg()).unwrap();
        let rec = Arc::new(Recorder::default());
        st.set_event_sink(rec.clone());
        (st, rec)
    }

    async fn wait_signed_in(st: &PlexState) -> AuthStatus {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while std::time::Instant::now() < deadline {
            let a = st.auth_status().await;
            if a.state == AuthState::SignedIn && a.server.is_some() {
                return a;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        panic!("never signed in: {:?}", st.auth_status().await);
    }

    #[tokio::test]
    async fn full_sign_in_connects_and_warns_about_settings() {
        let server = pms("m1", false).await;
        let tv = plex_tv(serde_json::json!([resource("m1", &server.uri())])).await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::new());
        let (st, rec) = state(dir.path(), &tv.uri(), store.clone());

        let mut opened = String::new();
        let pin = st
            .start_sign_in_with(
                |u| {
                    opened = u.to_string();
                    Ok(())
                },
                Duration::from_millis(10),
                Duration::from_secs(5),
            )
            .await
            .unwrap();
        assert_eq!(pin.code, "CODE");
        assert_eq!(opened, pin.auth_url);
        assert!(!pin.auth_url.contains(ACCT));

        let a = wait_signed_in(&st).await;
        assert_eq!(a.username.as_deref(), Some("listener"));
        assert_eq!(a.avatar.as_deref(), Some("/ext/https://plex.tv/users/abc/avatar?c=7"));
        let srv = a.server.unwrap();
        assert_eq!(srv.machine_id, "m1");
        assert_eq!(srv.connection, Some(ConnectionKind::Local));
        assert!(!a.needs_server_pick);
        assert_eq!(store.get(ACCOUNT_TOKEN).unwrap().unwrap().expose(), ACCT);
        // Health follows the sign-in a moment later, from the background check.
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while st.health().status != HealthStatus::Local && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        assert_eq!(st.health().status, HealthStatus::Local);
        assert!(st.client().await.is_ok());

        // settings warning toast arrives in the background
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while std::time::Instant::now() < deadline {
            if !rec.toasts().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            rec.toasts()
                .iter()
                .any(|t| t.contains("prefer local metadata"))
        );
        assert!(rec.names().iter().any(|n| n == EVENT_AUTH_CHANGED));
        assert!(rec.names().iter().any(|n| n == EVENT_HEALTH_CHANGED));
        // the token never shows up in any emitted payload
        assert!(!rec.all_text().contains(ACCT));
        // the disk cache has no token
        let raw = std::fs::read_to_string(DiscoveryCache::path(dir.path())).unwrap();
        assert!(!raw.contains(ACCT));
        assert!(!format!("{st:?}").contains(ACCT));

        st.sign_out().await.unwrap();
        assert_eq!(store.get(ACCOUNT_TOKEN).unwrap(), None);
        assert_eq!(st.auth_status().await.state, AuthState::SignedOut);
        assert_eq!(st.health().status, HealthStatus::NoAuth);
        assert_eq!(st.client().await.unwrap_err().kind(), "auth");
    }

    #[tokio::test]
    async fn sign_in_can_be_cancelled() {
        let tv = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/pins"))
            .respond_with(
                ResponseTemplate::new(201).set_body_json(serde_json::json!({"id": 1, "code": "C"})),
            )
            .mount(&tv)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/pins/1"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": 1, "code": "C"})),
            )
            .mount(&tv)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let (st, _rec) = state(dir.path(), &tv.uri(), Arc::new(MemoryStore::new()));
        st.start_sign_in_with(
            |_| Ok(()),
            Duration::from_millis(20),
            Duration::from_secs(60),
        )
        .await
        .unwrap();
        assert_eq!(st.auth_status().await.state, AuthState::Pending);
        st.cancel_sign_in();
        assert_eq!(st.auth_status().await.state, AuthState::SignedOut);
    }

    #[tokio::test]
    async fn early_requests_wait_for_the_saved_session() {
        let server = pms("m1", true).await;
        let tv = plex_tv(serde_json::json!([resource("m1", &server.uri())])).await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::new());
        store
            .set(ACCOUNT_TOKEN, &Token::new(ACCT).unwrap())
            .unwrap();
        let (st, _rec) = state(dir.path(), &tv.uri(), store);
        st.restore_in_background();
        // A plain client() this early fails; the startup-aware one waits.
        let c = st.client_when_ready(Duration::from_secs(10)).await;
        assert!(c.is_ok(), "{:?}", c.err());
    }

    #[tokio::test]
    async fn a_server_shared_with_this_account_appears_and_joins_the_connection_race() {
        let mine = pms("m1", true).await;
        let theirs = pms("m2", true).await;
        let tv = plex_tv(serde_json::json!([resource("m1", &mine.uri())])).await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::new());
        store.set(ACCOUNT_TOKEN, &Token::new(ACCT).unwrap()).unwrap();
        let (st, _rec) = state(dir.path(), &tv.uri(), store);
        st.restore().await.unwrap();
        let tag2 = crate::sid::tag("m2");
        assert!(st.client_for_tag(&tag2).await.is_err(), "not shared yet");
        // The friend's invite was accepted: plex.tv lists their server now.
        let mut shared = resource("m2", &theirs.uri());
        shared["owned"] = serde_json::json!(false);
        shared["name"] = serde_json::json!("Friend's Music");
        Mock::given(method("GET"))
            .and(path("/api/v2/resources"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([resource("m1", &mine.uri()), shared])))
            .with_priority(1)
            .mount(&tv)
            .await;
        let servers = st.refresh_servers().await.unwrap();
        assert_eq!(servers.len(), 2);
        let c = st.client_for_tag(&tag2).await.unwrap();
        assert_eq!(c.base_url().as_str().trim_end_matches('/'), theirs.uri());
        assert_eq!(st.machine_id().await.as_deref(), Some("m1"), "the connected server stays");
        // The list is kept for when plex.tv is down.
        let cache = DiscoveryCache::load(dir.path());
        assert!(cache.servers.iter().any(|s| s.machine_id == "m2"));
    }

    #[tokio::test]
    async fn only_the_owner_of_the_connected_server_counts_as_its_owner() {
        let dir = tempfile::tempdir().unwrap();
        let (st, _rec) = state(dir.path(), "http://127.0.0.1:9", Arc::new(MemoryStore::new()));
        assert_eq!(st.owns_current_server_now(), None, "not signed in");
        assert!(!st.owns_current_server().await);

        for owned in [true, false] {
            let server = pms("m1", true).await;
            let mut r = resource("m1", &server.uri());
            r["owned"] = serde_json::json!(owned);
            let tv = plex_tv(serde_json::json!([r])).await;
            let dir = tempfile::tempdir().unwrap();
            let store = Arc::new(MemoryStore::new());
            store.set(ACCOUNT_TOKEN, &Token::new(ACCT).unwrap()).unwrap();
            let (st, _rec) = state(dir.path(), &tv.uri(), store);
            st.restore().await.unwrap();
            assert_eq!(st.owns_current_server().await, owned);
            assert_eq!(st.owns_current_server_now(), Some(owned));
            // Asked while the session is being changed: the last answer.
            let _w = st.inner.session.write().await;
            assert_eq!(st.owns_current_server_now(), Some(owned));
        }
    }

    #[tokio::test]
    async fn the_owner_stays_the_owner_while_plex_is_out_of_reach() {
        let dir = tempfile::tempdir().unwrap();
        let (st, _rec) = state(dir.path(), "http://127.0.0.1:9", Arc::new(MemoryStore::new()));
        let cached = |id: &str, owned: bool| discovery::CachedServer { machine_id: id.into(), name: id.into(), owned, version: None, connections: Vec::new(), last_uri: None, last_kind: None };
        {
            // Signed in, the server picked last time known, nothing connected yet.
            let mut s = st.inner.session.write().await;
            s.account = Some(Token::new(ACCT).unwrap());
            s.cache.servers = vec![cached("mine", true), cached("theirs", false)];
            s.cache.selected = Some("mine".into());
        }
        assert_eq!(st.owns_current_server_now(), Some(true));
        assert!(st.owns_current_server().await);
        // Someone the server is only shared with is still refused.
        st.inner.session.write().await.cache.selected = Some("theirs".into());
        assert_eq!(st.owns_current_server_now(), Some(false));
        assert!(!st.owns_current_server().await);
        // No server picked yet: nobody's.
        st.inner.session.write().await.cache.selected = None;
        assert_eq!(st.owns_current_server_now(), Some(false));
    }

    #[tokio::test]
    async fn waiting_without_a_restore_returns_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let (st, _rec) = state(dir.path(), "http://127.0.0.1:9", Arc::new(MemoryStore::new()));
        let t = std::time::Instant::now();
        let c = st.client_when_ready(Duration::from_secs(10)).await;
        assert!(matches!(c, Err(AppError::Auth(_))));
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn restore_with_plex_tv_down_uses_cached_server() {
        let server = pms("m1", true).await;
        let dir = tempfile::tempdir().unwrap();
        // previous run cached the server
        let mut cache = DiscoveryCache::default();
        cache.servers.push(discovery::CachedServer {
            machine_id: "m1".into(),
            name: "Home".into(),
            owned: true,
            version: Some("1.43.4".into()),
            connections: vec![discovery::Connection {
                uri: server.uri(),
                kind: ConnectionKind::Local,
            }],
            last_uri: Some(server.uri()),
            last_kind: Some(ConnectionKind::Local),
        });
        cache.selected = Some("m1".into());
        cache.settings_checked.push("m1".into());
        cache.save(dir.path()).unwrap();
        let store = Arc::new(MemoryStore::new());
        store
            .set(ACCOUNT_TOKEN, &Token::new(ACCT).unwrap())
            .unwrap();
        // plex.tv: nothing listening
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead = format!("http://{}", l.local_addr().unwrap());
        drop(l);
        let (st, _rec) = state(dir.path(), &dead, store);
        let a = st.restore().await.unwrap();
        assert_eq!(a.state, AuthState::SignedIn);
        assert_eq!(a.server.unwrap().machine_id, "m1");
        let h = st.health();
        assert_eq!(h.status, HealthStatus::Local);
        assert!(h.banner.is_none());
        st.sign_out().await.unwrap();
    }

    #[tokio::test]
    async fn the_first_auth_answer_at_launch_waits_for_the_saved_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::new());
        store.set(ACCOUNT_TOKEN, &Token::new(ACCT).unwrap()).unwrap();
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead = format!("http://{}", l.local_addr().unwrap());
        drop(l);
        let (st, _rec) = state(dir.path(), &dead, store);
        // As at launch: the keychain hasn't been read yet.
        st.inner.account_read.send_replace(false);
        assert_eq!(st.auth_status().await.state, AuthState::SignedOut, "asking too early");
        let (_, a) = tokio::join!(st.restore(), st.auth_status_when_read(Duration::from_secs(2)));
        assert_eq!(a.state, AuthState::SignedIn, "no signed-out answer in between");
        // Nothing saved: the answer comes as soon as the keychain is read.
        let empty = tempfile::tempdir().unwrap();
        let (st2, _rec2) = state(empty.path(), &dead, Arc::new(MemoryStore::new()));
        st2.inner.account_read.send_replace(false);
        let (_, b) = tokio::join!(st2.restore(), st2.auth_status_when_read(Duration::from_secs(2)));
        assert_eq!(b.state, AuthState::SignedOut);
    }

    #[tokio::test]
    async fn revoked_token_on_restore_signs_out() {
        let tv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/resources"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&tv)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::new());
        store
            .set(ACCOUNT_TOKEN, &Token::new(ACCT).unwrap())
            .unwrap();
        let (st, _rec) = state(dir.path(), &tv.uri(), store.clone());
        let err = st.restore().await.unwrap_err();
        assert_eq!(err.kind(), "auth");
        assert_eq!(store.get(ACCOUNT_TOKEN).unwrap(), None);
        let a = st.auth_status().await;
        assert_eq!(a.state, AuthState::SignedOut);
        // The app stays open with a sign-in banner, not the welcome screen.
        assert!(a.reauth_required);
        let h = st.health();
        assert_eq!(h.banner.unwrap().message, "Please sign in again.");
        assert!(h.cached_only);
        // Signing out for real clears it.
        st.sign_out().await.unwrap();
        assert!(!st.auth_status().await.reauth_required);
        assert!(st.health().banner.is_none());
    }

    #[tokio::test]
    async fn access_removed_when_server_disappears() {
        let other = pms("m2", true).await;
        let tv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/resources"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                resource("m2", &other.uri()),
                resource("m3", &other.uri())
            ])))
            .mount(&tv)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/user"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .mount(&tv)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let cache = DiscoveryCache {
            selected: Some("gone".into()),
            ..Default::default()
        };
        cache.save(dir.path()).unwrap();
        let store = Arc::new(MemoryStore::new());
        store
            .set(ACCOUNT_TOKEN, &Token::new(ACCT).unwrap())
            .unwrap();
        let (st, _rec) = state(dir.path(), &tv.uri(), store);
        let a = st.restore().await.unwrap();
        assert!(a.needs_server_pick);
        assert!(a.server.is_none());
        let h = st.health();
        assert_eq!(h.banner.unwrap().kind, "accessRemoved");
        assert_eq!(st.servers().await.len(), 2);
    }

    #[tokio::test]
    async fn offline_server_then_health_tick() {
        // resources list a server nobody answers for
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead = format!("http://{}", l.local_addr().unwrap());
        drop(l);
        let tv = plex_tv(serde_json::json!([resource("m1", &dead)])).await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::new());
        store
            .set(ACCOUNT_TOKEN, &Token::new(ACCT).unwrap())
            .unwrap();
        let (st, _rec) = state(dir.path(), &tv.uri(), store);
        let a = st.restore().await.unwrap();
        let srv = a.server.unwrap();
        assert!(!srv.online);
        assert_eq!(st.health().status, HealthStatus::Offline);
        assert_eq!(st.client().await.unwrap_err().kind(), "network");
        st.health_tick().await;
        assert_eq!(st.health().status, HealthStatus::Offline);
        st.sign_out().await.unwrap();
    }

    #[tokio::test]
    async fn health_tick_detects_revoked_token() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/identity"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {"machineIdentifier": "m1"}
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let tv = plex_tv(serde_json::json!([resource("m1", &server.uri())])).await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::new());
        store
            .set(ACCOUNT_TOKEN, &Token::new(ACCT).unwrap())
            .unwrap();
        let (st, _rec) = state(dir.path(), &tv.uri(), store.clone());
        st.restore().await.unwrap();
        st.health_tick().await;
        let a = st.auth_status().await;
        assert_eq!(a.state, AuthState::SignedOut);
        assert!(a.reauth_required);
        assert_eq!(st.health().banner.unwrap().kind, "signIn");
        assert_eq!(store.get(ACCOUNT_TOKEN).unwrap(), None);
        // No more server calls while waiting for sign-in.
        assert!(st.client().await.is_err());
    }

    async fn connected(server: &MockServer) -> (PlexState, Arc<Recorder>, tempfile::TempDir, MockServer) {
        let tv = plex_tv(serde_json::json!([resource("m1", &server.uri())])).await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::new());
        store
            .set(ACCOUNT_TOKEN, &Token::new(ACCT).unwrap())
            .unwrap();
        let (st, rec) = state(dir.path(), &tv.uri(), store);
        st.restore().await.unwrap();
        assert_eq!(st.health().status, HealthStatus::Local);
        (st, rec, dir, tv)
    }

    fn bare_client(uri: &str) -> PlexClient {
        PlexClient::new(uri, Token::new(ACCT).unwrap(), Arc::new(ClientIdentity::with_id("cid")), Some(ConnectionKind::Local)).unwrap()
    }

    #[tokio::test]
    async fn a_reply_that_wont_decode_still_means_the_server_answered() {
        let server = MockServer::builder().start().await;
        // Cut off mid-reply, and a broken byte: neither decodes.
        Mock::given(method("GET"))
            .and(path("/identity"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(b"{\"MediaContainer\": {\"version\": \"1.4".to_vec(), "application/json"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(b"{\"MediaContainer\": [\xff".to_vec(), "application/json"))
            .mount(&server)
            .await;
        let uri = server.uri();
        let c = bare_client(&uri);
        let out = PlexState::ping(&c).await;
        assert!(
            matches!(out, ProbeOutcome::Ok { connection: ConnectionKind::Local, version: None, .. }),
            "answered, so reachable: {out:?}"
        );
        // A 404 from `/` is an answer too.
        server.reset().await;
        Mock::given(method("GET"))
            .and(path("/identity"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"MediaContainer": {"machineIdentifier": "m1"}})))
            .mount(&server)
            .await;
        assert!(matches!(PlexState::ping(&c).await, ProbeOutcome::Ok { .. }));
        // A server that doesn't answer at all is still unreachable.
        drop(server);
        assert_eq!(PlexState::ping(&bare_client(&uri)).await, ProbeOutcome::Unreachable);
    }

    #[tokio::test]
    async fn an_undecodable_reply_never_puts_the_app_offline() {
        let server = pms("m1", true).await;
        let (st, _rec, _d, _tv) = connected(&server).await;
        // `/` now answers with a body that won't decode.
        server.reset().await;
        Mock::given(method("GET"))
            .and(path("/identity"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"MediaContainer": {"machineIdentifier": "m1"}})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(b"{\"MediaContainer\": {\"friendlyName\": \"x\xff\"".to_vec(), "application/json"))
            .mount(&server)
            .await;
        for _ in 0..3 {
            st.health_tick().await;
            assert_eq!(st.health().status, HealthStatus::Local);
            assert!(!st.health().cached_only, "songs aren't greyed out");
        }
        st.sign_out().await.unwrap();
    }

    #[tokio::test]
    async fn a_reply_from_the_server_while_offline_asks_for_a_check_now() {
        let server = pms("m1", true).await;
        let (st, _rec, _d, _tv) = connected(&server).await;
        assert!(!st.should_recheck_on_answer(), "connected: nothing to check");
        st.inner.health.lock().on_rediscover_failed(now_ms(), true);
        assert!(st.should_recheck_on_answer(), "the server said something while marked offline");
        assert!(!st.should_recheck_on_answer(), "a burst of events asks once");
        // The check that follows brings it back.
        st.health_tick().await;
        assert_eq!(st.health().status, HealthStatus::Local);
        assert!(!st.health().cached_only);
        st.sign_out().await.unwrap();
    }

    #[tokio::test]
    async fn any_reply_through_the_server_client_while_offline_asks_for_a_check() {
        let server = pms("m1", true).await;
        let (st, _rec, _d, _tv) = connected(&server).await;
        let c = st.client().await.unwrap();
        st.inner.health.lock().on_rediscover_failed(now_ms(), true);
        assert!(st.health().cached_only);
        // Playback reports or a library read get answered: that reply asked
        // for the check (so the next one within the gap doesn't).
        c.root().await.unwrap();
        assert!(!st.should_recheck_on_answer(), "the reply already asked");
        st.health_tick().await;
        assert!(!st.health().cached_only);
        st.sign_out().await.unwrap();
    }

    #[tokio::test]
    async fn a_failed_check_just_after_waking_keeps_the_songs_playable() {
        let server = pms("m1", true).await;
        let (st, _rec, _d, _tv) = connected(&server).await;
        st.reconnect().await;
        // The network isn't back yet: the server doesn't answer.
        server.reset().await;
        st.health_tick().await;
        assert_eq!(st.health().status, HealthStatus::Local);
        assert!(!st.health().cached_only, "not offline on the first failure after waking");
        assert!(st.client().await.is_ok(), "the connection is kept for the retry");
        st.sign_out().await.unwrap();
    }

    #[tokio::test]
    async fn server_back_after_offline_is_announced() {
        let server = pms("m1", true).await;
        let (st, rec, _d, _tv) = connected(&server).await;
        st.inner.health.lock().on_rediscover_failed(now_ms(), true);
        st.emit_health();
        assert_eq!(st.health().banner.unwrap().kind, "offline");
        assert!(st.health().cached_only);
        st.health_tick().await;
        assert_eq!(st.health().status, HealthStatus::Local);
        assert!(rec.toasts().iter().any(|t| t == "Your server is back."));
        st.sign_out().await.unwrap();
    }

    #[tokio::test]
    async fn going_offline_stops_server_calls_and_coming_back_reconnects() {
        let server = pms("m1", true).await;
        let (st, _rec, _d, _tv) = connected(&server).await;
        st.set_offline_by_choice(true);
        assert!(st.offline_by_choice());
        assert!(st.client().await.is_err(), "no server calls while offline");
        assert!(st.health().cached_only);
        assert_eq!(st.health().banner.unwrap().kind, "goneOffline");
        // The connection is dropped in the background; wait for it so
        // coming back below can't race it.
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while st.inner.session.read().await.current.as_ref().is_some_and(|c| c.client.is_some())
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        // Requests made so far; a health tick sends none.
        let before = server.received_requests().await.unwrap_or_default().len();
        st.health_tick().await;
        assert_eq!(server.received_requests().await.unwrap_or_default().len(), before);
        st.set_offline_by_choice(false);
        assert!(!st.offline_by_choice());
        // Reconnecting happens in the background; tick until it has.
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            st.health_tick().await;
            let back = st.health().status == HealthStatus::Local && st.client().await.is_ok();
            if back || std::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        assert_eq!(st.health().status, HealthStatus::Local);
        assert!(st.client().await.is_ok());
        st.sign_out().await.unwrap();
    }

    #[tokio::test]
    async fn computer_offline_says_you_are_offline() {
        // Server and plex.tv both unreachable: the problem is this computer.
        let server = pms("m1", true).await;
        let (st, _rec, _d, tv) = connected(&server).await;
        drop(server);
        drop(tv);
        st.health_tick().await;
        let h = st.health();
        assert_eq!(h.status, HealthStatus::Offline);
        assert_eq!(h.banner.unwrap().message, "You're offline.");
        st.sign_out().await.unwrap();
    }

    #[tokio::test]
    async fn server_down_with_internet_says_server_offline() {
        let server = pms("m1", true).await;
        let (st, _rec, _d, _tv) = connected(&server).await;
        drop(server);
        st.health_tick().await;
        let b = st.health().banner.unwrap();
        assert_eq!(b.kind, "offline");
        assert!(b.message.starts_with("Your server is offline. Last seen"));
        st.sign_out().await.unwrap();
    }

    #[tokio::test]
    async fn playback_asking_for_the_server_checks_once_not_every_time() {
        let server = pms("m1", true).await;
        let (st, _rec, _d, _tv) = connected(&server).await;
        st.stop_background();
        let asked = |st: &PlexState| {
            let inner = st.inner.clone();
            async move { tokio::time::timeout(Duration::from_millis(300), inner.recheck.notified()).await.is_ok() }
        };
        while asked(&st).await {}
        st.look_again();
        assert!(asked(&st).await);
        st.look_again();
        assert!(!asked(&st).await, "a burst of failed tries asks once");
        *st.inner.looked_again_at.lock() = None;
        st.set_offline_by_choice(true);
        st.look_again();
        assert!(!asked(&st).await, "offline by choice stays offline");
        st.sign_out().await.unwrap();
    }

    #[tokio::test]
    async fn network_lost_is_immediate_and_reconnect_recovers() {
        let server = pms("m1", true).await;
        let (st, _rec, _d, _tv) = connected(&server).await;
        st.on_network_lost();
        assert_eq!(st.health().banner.unwrap().kind, "noInternet");
        // network back (or woke from sleep): reconnect pings right away
        st.reconnect().await;
        st.health_tick().await;
        assert_eq!(st.health().status, HealthStatus::Local);
        assert!(st.health().banner.is_none());
        st.sign_out().await.unwrap();
    }

    #[tokio::test]
    async fn scan_progress_from_server_events() {
        let server = pms("m1", true).await;
        let (st, _rec, _d, _tv) = connected(&server).await;
        // Only the event counting is under test: background pings and the
        // notification socket must not change health under it on a busy machine.
        st.stop_background();
        st.on_plex_event(&PlexEvent::Activity {
            event: "started".into(),
            uuid: "u1".into(),
            kind: "library.update.section".into(),
            title: None,
            subtitle: None,
            progress: Some(0),
            section_id: Some("3".into()),
        });
        for i in 0..4 {
            st.on_plex_event(&PlexEvent::LibraryUpdate {
                section_id: Some("3".into()),
                item_id: Some(format!("{i}")),
                item_type: Some(10),
                state: Some(0),
            });
        }
        st.on_plex_event(&PlexEvent::LibraryUpdate {
            section_id: Some("3".into()),
            item_id: Some("0".into()),
            item_type: Some(10),
            state: Some(5),
        });
        let scan = st.health().scan.unwrap();
        assert_eq!((scan.done, scan.total), (1, 4));
        st.on_plex_event(&PlexEvent::Activity {
            event: "ended".into(),
            uuid: "u1".into(),
            kind: "library.update.section".into(),
            title: None,
            subtitle: None,
            progress: Some(100),
            section_id: Some("3".into()),
        });
        assert!(st.health().scan.is_none());
        st.sign_out().await.unwrap();
    }

    #[tokio::test]
    async fn files_unavailable_and_back() {
        let server = pms("m1", true).await;
        let (st, _rec, _d, _tv) = connected(&server).await;
        st.set_files_available(false);
        let h = st.health();
        assert_eq!(h.banner.unwrap().kind, "filesUnavailable");
        assert!(h.cached_only);
        st.set_files_available(true);
        assert!(st.health().banner.is_none());
        st.sign_out().await.unwrap();
    }

    #[tokio::test]
    async fn health_tick_rediscovers_new_address() {
        // The server moves: plex.tv first lists A, A dies, plex.tv lists B.
        let a = pms("m1", true).await;
        let b = pms("m1", true).await;
        let tv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/resources"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!([resource("m1", &a.uri())])),
            )
            .up_to_n_times(1)
            .mount(&tv)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/resources"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!([resource("m1", &b.uri())])),
            )
            .mount(&tv)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::new());
        store
            .set(ACCOUNT_TOKEN, &Token::new(ACCT).unwrap())
            .unwrap();
        let (st, _rec) = state(dir.path(), &tv.uri(), store);
        st.restore().await.unwrap();
        let before = st.client().await.unwrap().base_url().clone();
        drop(a); // address A stops answering
        st.health_tick().await;
        let after = st.client().await.unwrap().base_url().clone();
        assert_ne!(before, after);
        assert_eq!(after.as_str().trim_end_matches('/'), b.uri());
        let h = st.health();
        assert_eq!(h.status, HealthStatus::Local);
        assert!(h.banner.is_none());
        st.sign_out().await.unwrap();
    }

    #[tokio::test]
    async fn woken_on_remote_moves_back_to_the_home_address() {
        // After a sleep the home network came up after the remote route had
        // already won the race. Remote keeps answering, so the ping alone
        // would stay on it for good.
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let home_uri = format!("http://{}", free.local_addr().unwrap());
        drop(free); // nothing listens at home yet
        let away = pms("m1", true).await;
        let mut r = resource("m1", &home_uri);
        r["connections"] = serde_json::json!([
            {"protocol": "http", "uri": home_uri, "local": true, "relay": false},
            {"protocol": "http", "uri": away.uri(), "local": false, "relay": false},
        ]);
        let tv = plex_tv(serde_json::json!([r])).await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::new());
        store.set(ACCOUNT_TOKEN, &Token::new(ACCT).unwrap()).unwrap();
        let (st, _rec) = state(dir.path(), &tv.uri(), store);
        st.restore().await.unwrap();
        st.stop_background();
        assert_eq!(st.health().status, HealthStatus::Remote);
        // Home still down: the try misses and the remote connection stays.
        st.health_tick().await;
        assert_eq!(st.health().status, HealthStatus::Remote);
        assert_eq!(st.client().await.unwrap().base_url().as_str().trim_end_matches('/'), away.uri());
        // Home comes up. The next try is a while off, but waking tries now.
        let listener = std::net::TcpListener::bind(home_uri.trim_start_matches("http://")).unwrap();
        let _home = pms_on(MockServer::builder().listener(listener).start().await, "m1", true).await;
        st.health_tick().await;
        assert_eq!(st.health().status, HealthStatus::Remote, "not tried again this soon");
        st.reconnect().await;
        st.stop_background();
        st.health_tick().await;
        assert_eq!(st.health().status, HealthStatus::Local);
        assert_eq!(st.client().await.unwrap().base_url().as_str().trim_end_matches('/'), home_uri);
        st.sign_out().await.unwrap();
    }

    const JPEG: [u8; 6] = [0xFF, 0xD8, 0xFF, 0xE0, 1, 2];

    /// Signed in to a server that plex.tv lists only as a remote or relay
    /// address (away from home); its photo transcoder serves one image.
    async fn away_from_home(relay: bool) -> (MockServer, MockServer, tempfile::TempDir, PlexState) {
        use wiremock::matchers::query_param;
        let server = pms("m1", true).await;
        Mock::given(method("GET"))
            .and(path("/photo/:/transcode"))
            .and(query_param("url", "/library/metadata/1/thumb/2"))
            .and(header("x-plex-token", ACCT))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(JPEG.to_vec()))
            .mount(&server)
            .await;
        let mut r = resource("m1", &server.uri());
        r["connections"] = serde_json::json!([{"protocol": "http", "uri": server.uri(), "local": false, "relay": relay}]);
        let tv = plex_tv(serde_json::json!([r])).await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::new());
        store.set(ACCOUNT_TOKEN, &Token::new(ACCT).unwrap()).unwrap();
        let (st, _rec) = state(dir.path(), &tv.uri(), store);
        st.restore().await.unwrap();
        let want = if relay { HealthStatus::Relay } else { HealthStatus::Remote };
        assert_eq!(st.health().status, want);
        (server, tv, dir, st)
    }

    /// The art URL the UI makes for a path (`convertFileSrc(path, "art")`).
    fn ui_art_uri(path: &str) -> String {
        let enc = percent_encoding::utf8_percent_encode(path, percent_encoding::NON_ALPHANUMERIC);
        format!("http://art.localhost/{enc}?w=300&h=300")
    }

    async fn art_away_from_home(relay: bool) {
        use crate::db::artcache::{ArtCache, DEFAULT_CAP_BYTES, parse_art_uri};
        let (server, _tv, dir, st) = away_from_home(relay).await;
        // Items read from the server carry its tag, and so do their images.
        let thumb = format!("{}:/library/metadata/1/thumb/2", crate::sid::tag("m1"));
        let fetcher = Arc::new(crate::bridge::PlexArt(st.clone()));
        let cache = ArtCache::open(dir.path().join("art"), DEFAULT_CAP_BYTES, fetcher.clone()).unwrap();
        let (p, w, h) = parse_art_uri(&ui_art_uri(&thumb)).unwrap();
        let art = cache.get_or_fetch(&p, w, h).await.unwrap();
        assert_eq!(&art.bytes[..], &JPEG);
        assert_eq!(art.content_type, "image/jpeg");
        // The server stops answering: the cached cover is still shown.
        drop(server);
        drop(cache);
        let cache = ArtCache::open(dir.path().join("art"), DEFAULT_CAP_BYTES, fetcher).unwrap();
        let again = cache.get_or_fetch(&p, w, h).await.unwrap();
        assert_eq!(&again.bytes[..], &JPEG);
        st.sign_out().await.unwrap();
    }

    #[tokio::test]
    async fn art_loads_over_remote_access() {
        art_away_from_home(false).await;
    }

    #[tokio::test]
    async fn art_loads_over_the_relay() {
        art_away_from_home(true).await;
    }

    /// Signed in to m1, with a second server m2 on the account whose album 5
    /// has a MusicBrainz id. Both answer `/library/metadata/5`, differently.
    async fn two_servers() -> (MockServer, MockServer, MockServer, tempfile::TempDir, PlexState) {
        let m1 = pms("m1", true).await;
        let m2 = pms("m2", true).await;
        for (s, guid) in [(&m1, "mbid://wrong-server"), (&m2, "mbid://right-server")] {
            Mock::given(method("GET"))
                .and(path("/library/metadata/5"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "MediaContainer": {"Metadata": [{"ratingKey": "5", "type": "album", "title": "Album", "Guid": [{"id": guid}]}]}
                })))
                .mount(s)
                .await;
        }
        let tv = plex_tv(serde_json::json!([resource("m1", &m1.uri()), resource("m2", &m2.uri())])).await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::new());
        store.set(ACCOUNT_TOKEN, &Token::new(ACCT).unwrap()).unwrap();
        let (st, _rec) = state(dir.path(), &tv.uri(), store);
        st.restore().await.unwrap();
        if st.tag().await.is_none() {
            st.select_server("m1").await.unwrap();
        }
        assert_eq!(st.tag().await, Some(crate::sid::tag("m1")));
        (m1, m2, tv, dir, st)
    }

    /// A keychain that won't write the server token.
    struct StuckKeychain(MemoryStore);
    impl TokenStore for StuckKeychain {
        fn get(&self, account: &str) -> AppResult<Option<Token>> {
            self.0.get(account)
        }
        fn set(&self, account: &str, token: &Token) -> AppResult<()> {
            if account == SERVER_TOKEN {
                return Err(AppError::Internal("keychain locked".into()));
            }
            self.0.set(account, token)
        }
        fn delete(&self, account: &str) -> AppResult<()> {
            if account == SERVER_TOKEN {
                return Err(AppError::Internal("keychain locked".into()));
            }
            self.0.delete(account)
        }
    }

    /// A keychain that can't be read until it's opened (an iPhone locked
    /// since it restarted).
    struct LockedKeychain(MemoryStore, std::sync::atomic::AtomicBool);
    impl TokenStore for LockedKeychain {
        fn get(&self, account: &str) -> AppResult<Option<Token>> {
            if !self.1.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(AppError::Internal("keychain is locked or unavailable".into()));
            }
            self.0.get(account)
        }
        fn set(&self, account: &str, token: &Token) -> AppResult<()> {
            self.0.set(account, token)
        }
        fn delete(&self, account: &str) -> AppResult<()> {
            self.0.delete(account)
        }
    }

    #[tokio::test]
    async fn a_keychain_that_cannot_be_read_yet_is_not_signed_out_and_is_read_again() {
        use std::sync::atomic::Ordering::SeqCst;
        let m1 = pms("m1", true).await;
        let tv = plex_tv(serde_json::json!([resource("m1", &m1.uri())])).await;
        let dir = tempfile::tempdir().unwrap();
        let inner = MemoryStore::new();
        inner.set(ACCOUNT_TOKEN, &Token::new(ACCT).unwrap()).unwrap();
        let store = Arc::new(LockedKeychain(inner, std::sync::atomic::AtomicBool::new(false)));
        let st = PlexState::with_parts(dir.path().to_path_buf(), store.clone(), &tv.uri(), cfg()).unwrap();
        st.inner.reread_sign_in.store(true, SeqCst);
        assert_eq!(st.saved_sign_in(), SavedSignIn::Unknown, "nothing read yet");
        assert!(st.restore().await.is_err());
        assert_eq!(st.saved_sign_in(), SavedSignIn::Unknown, "a locked keychain isn't a sign-out");
        // The phone is unlocked and the app comes to the front.
        store.1.store(true, SeqCst);
        st.reconnect().await;
        let a = wait_signed_in(&st).await;
        assert_eq!(a.server.unwrap().machine_id, "m1");
        assert_eq!(st.saved_sign_in(), SavedSignIn::Saved);
        st.sign_out().await.unwrap();
        assert_eq!(st.saved_sign_in(), SavedSignIn::None);
    }

    #[tokio::test]
    async fn a_mac_does_not_ask_the_keychain_again_by_itself() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(LockedKeychain(MemoryStore::new(), std::sync::atomic::AtomicBool::new(false)));
        let st = PlexState::with_parts(dir.path().to_path_buf(), store, "http://127.0.0.1:9", cfg()).unwrap();
        st.inner.reread_sign_in.store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(st.restore().await.is_err());
        assert!(!st.restore_again().await);
    }

    #[tokio::test]
    async fn a_saved_sign_in_with_no_server_list_starts_again_when_the_network_comes_back() {
        // Launched with no way out and nothing on disk: plex.tv didn't answer.
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::new());
        store.set(ACCOUNT_TOKEN, &Token::new(ACCT).unwrap()).unwrap();
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead = format!("http://{}", l.local_addr().unwrap());
        drop(l);
        let (st, _rec) = state(dir.path(), &dead, store.clone());
        assert!(st.restore().await.is_err());
        assert_eq!(st.saved_sign_in(), SavedSignIn::Saved, "still signed in");
        assert!(st.restore_again().await, "nothing would ever connect");
        // For a song that wants to play that's out of reach, worth waiting
        // for, and asking for it starts the search again.
        assert!(matches!(st.client().await, Err(AppError::Network(_))));
        assert!(matches!(st.client_for(&crate::sid::qualify("m1", "12")).await, Err(AppError::Network(_))));
        st.inner.restored.send_replace(true);
        let mut again = st.inner.restored.subscribe();
        st.look_again();
        tokio::time::timeout(Duration::from_secs(5), again.changed()).await.expect("never tried again").unwrap();
        again.wait_for(|done| *done).await.unwrap();
        // Once connected, a network change is only a re-check.
        let m1 = pms("m1", true).await;
        let tv = plex_tv(serde_json::json!([resource("m1", &m1.uri())])).await;
        let (st, _rec) = state(dir.path(), &tv.uri(), store.clone());
        st.restore().await.unwrap();
        assert!(!st.restore_again().await);
        // An account plex.tv says has no servers isn't asked again each time.
        let empty = plex_tv(serde_json::json!([])).await;
        let (st2, _rec) = state(tempfile::tempdir().unwrap().path(), &empty.uri(), store);
        st2.restore().await.unwrap();
        assert!(!st2.restore_again().await);
        st.sign_out().await.unwrap();
        assert!(!st.restore_again().await, "signed out stays signed out");
    }

    #[tokio::test]
    async fn a_server_choice_that_cannot_be_saved_says_so_and_still_works() {
        let m1 = pms("m1", true).await;
        let tv = plex_tv(serde_json::json!([resource("m1", &m1.uri())])).await;
        let dir = tempfile::tempdir().unwrap();
        let inner = MemoryStore::new();
        inner.set(ACCOUNT_TOKEN, &Token::new(ACCT).unwrap()).unwrap();
        let st = PlexState::with_parts(dir.path().to_path_buf(), Arc::new(StuckKeychain(inner)), &tv.uri(), cfg()).unwrap();
        let rec = Arc::new(Recorder::default());
        st.set_event_sink(rec.clone());
        st.restore().await.unwrap();
        // The cache file can't be written either.
        let cache = DiscoveryCache::path(dir.path());
        // A background save from restore can put the file back between the two steps.
        let mut blocked = false;
        for _ in 0..100 {
            let _ = std::fs::remove_file(&cache);
            if std::fs::create_dir_all(cache.join("in-the-way")).is_ok() {
                blocked = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(blocked, "the cache path is blocked by a folder");
        st.select_server("m1").await.unwrap();
        assert!(rec.toasts().iter().any(|t| t.contains("couldn't save your choice of Home")), "{:?}", rec.toasts());
        assert!(st.client().await.is_ok(), "connected anyway");
        assert!(!rec.all_text().contains(ACCT));
        st.sign_out().await.unwrap();
    }

    #[tokio::test]
    async fn an_albums_details_come_from_its_own_server() {
        use crate::artistinfo::service::{MbidLookup, PlexMbid};
        let (_m1, _m2, _tv, _dir, st) = two_servers().await;
        let album = format!("{}:5", crate::sid::tag("m2"));
        let mbid = PlexMbid(st.clone()).album_mbid(&album).await.unwrap();
        assert_eq!(mbid.as_deref(), Some("right-server"));
        st.sign_out().await.unwrap();
    }

    #[tokio::test]
    async fn a_tracks_file_is_read_from_its_own_server() {
        use crate::tags::scan::PartSource;
        let (_m1, m2, _tv, _dir, st) = two_servers().await;
        let track = format!("{}:6", crate::sid::tag("m2"));
        let src = crate::tags::commands::PlexParts(st.clone()).part(&track, "/library/parts/9/1/file.flac").await.unwrap();
        assert_eq!(src.url, format!("{}/library/parts/9/1/file.flac", m2.uri()));
        st.sign_out().await.unwrap();
    }

    // ---- first setup ------------------------------------------------------

    /// A server with only a film library: it answers, but has no music.
    async fn pms_without_music(machine: &str) -> MockServer {
        let s = MockServer::builder().start().await;
        Mock::given(method("GET"))
            .and(path("/identity"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {"machineIdentifier": machine, "version": "1.43.4"}
            })))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/library/sections"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {"Directory": [{"key": "1", "type": "movie", "title": "Films"}]}
            })))
            .mount(&s)
            .await;
        s
    }

    fn shared(mut r: serde_json::Value, name: &str) -> serde_json::Value {
        r["owned"] = serde_json::json!(false);
        r["name"] = serde_json::json!(name);
        r
    }

    fn discovered(id: &str, owned: bool, online: bool) -> DiscoveredServer {
        DiscoveredServer {
            machine_id: id.into(),
            name: id.into(),
            owned,
            presence: online,
            version: None,
            connections: vec![],
            access_token: None,
        }
    }

    #[test]
    fn the_server_to_use_is_the_one_with_the_music() {
        let music = |l: &[(&str, bool)]| l.iter().map(|(k, v)| (k.to_string(), *v)).collect::<std::collections::HashMap<_, _>>();
        let mine = discovered("mine", true, true);
        let friend = discovered("friend", false, true);
        let other = discovered("other", false, true);
        // A friend's music beats your own film server.
        assert_eq!(pick_server(&[mine.clone(), friend.clone()], &music(&[("mine", false), ("friend", true)])).as_deref(), Some("friend"));
        // Music on both: your own.
        assert_eq!(pick_server(&[mine.clone(), friend.clone()], &music(&[("mine", true), ("friend", true)])).as_deref(), Some("mine"));
        // Music on two friends' servers and none of your own: you choose.
        assert_eq!(pick_server(&[friend.clone(), other.clone()], &music(&[("friend", true), ("other", true)])), None);
        // Nothing answered: your own server, if you have one.
        assert_eq!(pick_server(&[mine.clone(), friend.clone()], &music(&[])).as_deref(), Some("mine"));
        assert_eq!(pick_server(&[friend.clone(), other.clone()], &music(&[])), None);
        // An offline server never counts, so the only one online is it.
        let off = discovered("off", true, false);
        assert_eq!(pick_server(&[off.clone(), friend.clone()], &music(&[])).as_deref(), Some("friend"));
        assert_eq!(pick_server(&[off, discovered("off2", false, false)], &music(&[])), None);
        // Your own said no music and the friend's didn't answer in time: not yours.
        assert_eq!(pick_server(&[mine.clone(), friend.clone()], &music(&[("mine", false)])).as_deref(), Some("friend"));
        // Every one said no music: your own, which then says how to add a library.
        assert_eq!(pick_server(&[mine, friend], &music(&[("mine", false), ("friend", false)])).as_deref(), Some("mine"));
    }

    #[test]
    fn a_sign_in_that_did_not_finish_is_said_plainly() {
        let ran_out = sign_in_error_text(&AppError::Auth("The sign-in code expired. Try again.".into()));
        assert!(ran_out.contains("took too long"), "{ran_out}");
        let timed_out = sign_in_error_text(&AppError::Auth("Sign-in timed out. Try again.".into()));
        assert_eq!(timed_out, ran_out);
        assert_eq!(sign_in_error_text(&AppError::Network("Couldn't connect.".into())), PLEX_TV_UNREACHABLE);
        assert!(!sign_in_error_text(&AppError::Internal("boom".into())).contains("boom"), "no internals on the screen");
    }

    #[tokio::test]
    async fn a_first_sign_in_with_several_servers_connects_to_the_one_with_music() {
        let films = pms_without_music("m1").await;
        let music = pms("m2", true).await;
        let tv = plex_tv(serde_json::json!([resource("m1", &films.uri()), shared(resource("m2", &music.uri()), "Friend's Music")])).await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::new());
        store.set(ACCOUNT_TOKEN, &Token::new(ACCT).unwrap()).unwrap();
        let (st, _rec) = state(dir.path(), &tv.uri(), store);
        let a = st.restore().await.unwrap();
        assert!(!a.needs_server_pick, "nothing to ask");
        assert_eq!(st.machine_id().await.as_deref(), Some("m2"));
        let list = st.servers().await;
        let has = |id: &str| list.iter().find(|s| s.machine_id == id).unwrap().has_music;
        assert_eq!(has("m1"), Some(false));
        assert_eq!(has("m2"), Some(true));
        st.sign_out().await.unwrap();
    }

    #[tokio::test]
    async fn music_on_several_servers_picks_your_own() {
        let theirs = pms("m1", true).await;
        let mine = pms("m2", true).await;
        let tv = plex_tv(serde_json::json!([shared(resource("m1", &theirs.uri()), "Friend's Music"), resource("m2", &mine.uri())])).await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::new());
        store.set(ACCOUNT_TOKEN, &Token::new(ACCT).unwrap()).unwrap();
        let (st, _rec) = state(dir.path(), &tv.uri(), store);
        st.restore().await.unwrap();
        assert_eq!(st.machine_id().await.as_deref(), Some("m2"));
        st.sign_out().await.unwrap();
    }

    #[tokio::test]
    async fn two_friends_servers_with_music_still_ask() {
        let a = pms("m1", true).await;
        let b = pms("m2", true).await;
        let tv = plex_tv(serde_json::json!([shared(resource("m1", &a.uri()), "Sam"), shared(resource("m2", &b.uri()), "Alex")])).await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::new());
        store.set(ACCOUNT_TOKEN, &Token::new(ACCT).unwrap()).unwrap();
        let (st, _rec) = state(dir.path(), &tv.uri(), store);
        let status = st.restore().await.unwrap();
        assert!(status.needs_server_pick);
        assert_eq!(status.problem, None);
        assert!(st.servers().await.iter().all(|s| s.has_music == Some(true)), "the list says both have music");
        st.sign_out().await.unwrap();
    }

    #[tokio::test]
    async fn an_account_with_no_server_says_so() {
        let tv = plex_tv(serde_json::json!([])).await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::new());
        store.set(ACCOUNT_TOKEN, &Token::new(ACCT).unwrap()).unwrap();
        let (st, _rec) = state(dir.path(), &tv.uri(), store);
        let a = st.restore().await.unwrap();
        assert_eq!(a.state, AuthState::SignedIn);
        assert!(!a.needs_server_pick);
        assert_eq!(a.problem.as_deref(), Some("noServers"));
        // Signing out clears it: the sign-in screen has nothing to explain.
        st.sign_out().await.unwrap();
        assert_eq!(st.auth_status().await.problem, None);
    }

    #[tokio::test]
    async fn plex_tv_not_answering_after_sign_in_says_so_and_try_again_recovers() {
        let server = pms("m1", true).await;
        let tv = MockServer::builder().start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/resources"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&tv)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::new());
        store.set(ACCOUNT_TOKEN, &Token::new(ACCT).unwrap()).unwrap();
        let (st, _rec) = state(dir.path(), &tv.uri(), store);
        let _ = st.restore().await;
        let a = st.auth_status().await;
        assert_eq!(a.state, AuthState::SignedIn);
        assert_eq!(a.problem.as_deref(), Some("noServerList"));
        // plex.tv answers again; Try again connects.
        Mock::given(method("GET"))
            .and(path("/api/v2/resources"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([resource("m1", &server.uri())])))
            .with_priority(1)
            .mount(&tv)
            .await;
        st.check_now().await;
        let a = st.auth_status().await;
        assert_eq!(a.problem, None);
        assert_eq!(a.server.map(|s| s.machine_id).as_deref(), Some("m1"));
        st.sign_out().await.unwrap();
    }

    #[tokio::test]
    async fn a_sign_in_that_runs_out_says_so_on_the_sign_in_screen() {
        let tv = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/pins"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({"id": 1, "code": "C"})))
            .mount(&tv)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/pins/1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": 1, "code": "C"})))
            .mount(&tv)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let (st, rec) = state(dir.path(), &tv.uri(), Arc::new(MemoryStore::new()));
        st.start_sign_in_with(|_| Ok(()), Duration::from_millis(10), Duration::from_millis(80)).await.unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while st.auth_status().await.state == AuthState::Pending && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let a = st.auth_status().await;
        assert_eq!(a.state, AuthState::SignedOut);
        assert!(a.sign_in_error.as_deref().is_some_and(|e| e.contains("took too long")), "{a:?}");
        assert!(rec.toasts().is_empty(), "said on the screen, not in a toast nobody sees there");
        // The next try starts clean.
        st.start_sign_in_with(|_| Ok(()), Duration::from_millis(10), Duration::from_secs(60)).await.unwrap();
        assert_eq!(st.auth_status().await.sign_in_error, None);
        st.cancel_sign_in();
    }

    #[tokio::test]
    async fn plex_tv_out_of_reach_when_signing_in_is_said_plainly() {
        let tv = MockServer::builder().start().await;
        let uri = tv.uri();
        drop(tv);
        let dir = tempfile::tempdir().unwrap();
        let (st, _rec) = state(dir.path(), &uri, Arc::new(MemoryStore::new()));
        let e = st.start_sign_in_with(|_| Ok(()), Duration::from_millis(10), Duration::from_secs(5)).await.unwrap_err();
        assert_eq!(e.kind(), "network");
        assert!(e.to_string().ends_with(PLEX_TV_UNREACHABLE), "{e}");
    }

    #[tokio::test]
    async fn a_browser_that_would_not_open_is_reported() {
        let tv = plex_tv(serde_json::json!([])).await;
        let dir = tempfile::tempdir().unwrap();
        let (st, _rec) = state(dir.path(), &tv.uri(), Arc::new(MemoryStore::new()));
        let pin = st
            .start_sign_in_with(|_| Err(AppError::Internal("no browser".into())), Duration::from_secs(60), Duration::from_secs(60))
            .await
            .unwrap();
        assert!(!pin.opened);
        st.cancel_sign_in();
    }
}
