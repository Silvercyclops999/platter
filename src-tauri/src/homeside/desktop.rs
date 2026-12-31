//! The desktop's side of Platter Bridge: Settings > Bridge (list, unpair;
//! Bridges on the same Plex account link by themselves, `super::account`;
//! pairing with a code stays for a Bridge not signed in to Plex), sending the Bridge how to reach Lidarr and Plex (sealed), keeping
//! shared Lidarr state in step with it, and the route through it for a
//! desktop away from home.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, mpsc, watch};

use super::code::PairCode;
use super::link::Link;
use super::links::{Links, Outbox};
use super::pair::{Joining, Offer};
use super::peer::{self, Clock, Incoming, Wire};
use super::route::{self, BridgeRoute, Pending};
use super::wire::{BridgeConfig, BridgeStatus, MusicAccess, Msg};
use crate::db::DbHandle;
use crate::db::store::{kv_get, kv_set};
use crate::error::{AppError, AppResult};
use crate::lidarr::Lidarr;
use crate::lidarr::api::LidarrRoute;
use crate::lidarr::homeside::QueuedWrite;
use crate::lidarr::waves::Waves;
use crate::plex::PlexState;
use crate::plex::keychain::TokenStore;
use crate::social::listen::relay::{RelayEvent, RelayFactory};
use crate::sync::SyncStore;
use crate::sync::store::{FOLLOWS, LIDARR, TRANSCRIPTS};

/// A Bridge heard from within this long counts as answering (it says
/// it's alive every hour, so one missed heartbeat is fine).
pub const ONLINE_S: i64 = 150 * 60;
const SETTLE: Duration = Duration::from_secs(3);
/// A change to who's followed waits this long, so several go in one plan.
const RADAR_SETTLE: Duration = Duration::from_secs(60);
/// How long "Add the Bridge" waits for the Bridge's answer.
pub const JOIN_WAIT: Duration = Duration::from_secs(60);
/// Told which songs got lyrics from a Bridge: (song, words found).
pub type OnLyrics = Arc<dyn Fn(Vec<(String, bool)>) + Send + Sync>;

/// A song asked of a Bridge isn't asked again for this long.
pub const ASK_AGAIN_S: i64 = 30 * 60;
/// "Writing down the words" shows this long after an ask.
pub const WRITING_S: i64 = 10 * 60;
/// A changed have list goes to a Bridge at most this often.
pub const HAVE_EVERY_S: i64 = 3600;
/// Most song ids in one have list (as many as a Bridge keeps).
pub const HAVE_MAX: usize = super::lyrics::HAVE_MAX;
/// A Bridge kept waiting by a busy server this long gives the background
/// batch back to this computer.
pub const BUSY_RELEASE_S: i64 = 6 * 3600;

/// Asks a computer of the user's that writes lyrics down for this device
/// and is on now: true when one took the ask.
pub type ComputerAsk = Arc<dyn Fn(Vec<String>) -> futures::future::BoxFuture<'static, bool> + Send + Sync>;

/// The songs asked to be written down, and whether a computer took them
/// (the Bridge did otherwise). Empty: nothing was asked.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WantedLyrics {
    pub ids: Vec<String>,
    pub by_computer: bool,
}

/// The songs this device has lyrics for (written, edited, transcribed here
/// or on another computer, or transcribed with no words found), for a
/// Bridge to skip. Songs a Bridge transcribed are left out: it has those.
pub fn have_list(db: &DbHandle, store: &SyncStore) -> AppResult<Vec<String>> {
    let from_bridge: std::collections::HashSet<String> = store
        .entries(&[TRANSCRIPTS.name()])?
        .into_values()
        .flat_map(|m| m.into_iter())
        .filter(|(_, e)| e.device.starts_with(super::run::DEVICE_PREFIX))
        .filter_map(|(k, _)| k.rsplit_once('|').map(|(id, _)| id.to_string()))
        .collect();
    db.read(|c| {
        let mut st = c.prepare("SELECT track_id, auto IS NULL FROM user_lyrics UNION ALL SELECT track_id, 0 FROM lyrics_auto_empty")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)))?;
        let mut out: Vec<String> = rows.filter_map(Result::ok).filter(|(id, own)| *own || !from_bridge.contains(id)).map(|(id, _)| id).collect();
        out.sort();
        out.dedup();
        out.truncate(HAVE_MAX);
        Ok(out)
    })
}

fn seen_key(id: &str) -> String {
    format!("bridge.seen.{id}")
}

/// The radar plan last sent to a Bridge (`Desktop::send_radar_plan`).
fn radar_sent_key(id: &str) -> String {
    format!("bridge.radarSent.{id}")
}

/// What the desktop last heard from a Bridge (this device only).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Seen {
    pub last_seen: Option<i64>,
    /// When its last status came (unix s).
    #[serde(default)]
    pub status_at: Option<i64>,
    #[serde(default)]
    pub status: Option<BridgeStatus>,
    #[serde(default)]
    pub music: MusicAccess,
    /// It can run Bring in my listening.
    #[serde(default)]
    pub waves: bool,
    /// It can run the daily look for followed artists.
    #[serde(default)]
    pub radar: bool,
    /// It can keep a connected streaming account in step.
    #[serde(default)]
    pub imports: bool,
    /// It does a whole Lidarr job in one message.
    #[serde(default)]
    pub asks: bool,
    /// Since when (unix s) its lyrics work has waited on a busy server.
    #[serde(default)]
    pub lyrics_busy_since: Option<i64>,
}

/// One paired Bridge, for Settings.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub paired_at: i64,
    pub last_seen: Option<i64>,
    pub online: bool,
    pub status: Option<BridgeStatus>,
    pub music: MusicAccess,
    /// Found on the Plex account (no code).
    pub auto: bool,
}

/// A code waiting for its Bridge.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairStart {
    pub code: String,
    /// Unix seconds.
    pub expires_at: i64,
}

/// Everything Settings > Bridge shows.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeOverview {
    pub bridges: Vec<BridgeInfo>,
    pub pairing: Option<PairStart>,
    /// Lidarr settings changes a Bridge queued for a yes.
    pub queued: Vec<QueuedWrite>,
}

pub struct DesktopDeps {
    pub db: DbHandle,
    pub keys: Arc<dyn TokenStore>,
    pub relays: Arc<dyn RelayFactory>,
    pub clock: Clock,
    pub store: SyncStore,
    pub lidarr: Lidarr,
    pub plex: Option<PlexState>,
    /// This computer's name.
    pub name: Arc<dyn Fn() -> String + Send + Sync>,
}

pub struct Desktop {
    d: DesktopDeps,
    pub wire: Arc<Wire>,
    pending: Arc<Pending>,
    tx: mpsc::Sender<Incoming>,
    rx: Mutex<Option<mpsc::Receiver<Incoming>>>,
    listeners: Mutex<HashMap<String, watch::Sender<bool>>>,
    pairing: Mutex<Option<(PairStart, watch::Sender<bool>)>>,
    /// Welcomes waiting for their link's listener to open.
    welcomes: Mutex<HashMap<String, (String, String, String)>>,
    links_changed: Notify,
    /// A Bridge said something about the connected account.
    imports_news: Notify,
    notify: RwLock<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// The settings last sent, per link (this run only), so a change goes out.
    sent_config: Mutex<HashMap<String, String>>,
    /// Bring in my listening, which a Bridge can run.
    waves: RwLock<Option<Waves>>,
    waves_changed: Arc<Notify>,
    /// The plan last sent, per link (this run only).
    sent_plan: Mutex<HashMap<String, String>>,
    /// The release radar, whose daily look a Bridge runs too.
    radar: RwLock<Option<crate::radar::Radar>>,
    /// Lyrics a Bridge made were saved here: (song, words found).
    on_lyrics: RwLock<Option<OnLyrics>>,
    /// The have list last sent, per link (this run only): its digest and when.
    sent_have: Mutex<HashMap<String, (u64, i64)>>,
    /// Songs whose lyrics a Bridge was asked to write down (this run only): when.
    asked_lyrics: Mutex<HashMap<String, i64>>,
    /// Look at the account's devices again (a code-paired Bridge said who it is).
    relook: RwLock<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Desktop {
    pub fn new(d: DesktopDeps) -> Arc<Self> {
        let links = Links::new(d.db.clone(), d.keys.clone());
        let wire = Arc::new(Wire::new(links, d.relays.clone(), d.clock.clone()));
        let (tx, rx) = mpsc::channel(64);
        let me = Arc::new(Self {
            d,
            wire,
            pending: Arc::default(),
            tx,
            rx: Mutex::new(Some(rx)),
            listeners: Mutex::default(),
            pairing: Mutex::default(),
            welcomes: Mutex::default(),
            links_changed: Notify::new(),
            imports_news: Notify::new(),
            notify: RwLock::default(),
            sent_config: Mutex::default(),
            waves: RwLock::default(),
            waves_changed: Arc::new(Notify::new()),
            sent_plan: Mutex::default(),
            radar: RwLock::default(),
            on_lyrics: RwLock::default(),
            sent_have: Mutex::default(),
            asked_lyrics: Mutex::default(),
            relook: RwLock::default(),
        });
        // Lidarr's last route: through a Bridge that's answering.
        let weak = Arc::downgrade(&me);
        me.d.lidarr.set_bridge_route(Some(Arc::new(move || weak.upgrade().and_then(|d| d.route()))));
        let weak = Arc::downgrade(&me);
        me.d.lidarr.set_bridge_linked(Arc::new(move || weak.upgrade().is_some_and(|d| !d.wire.links.all().is_empty())));
        let weak = Arc::downgrade(&me);
        me.d.lidarr.set_home_staging(Arc::new(move || weak.upgrade().and_then(|d| d.home_staging())));
        me
    }

    pub fn set_relook(&self, f: Arc<dyn Fn() + Send + Sync>) {
        *self.relook.write() = Some(f);
    }

    /// Look at the account's devices again soon (a Bridge isn't answering).
    pub fn relook_now(&self) {
        if let Some(f) = self.relook.read().clone() {
            f();
        }
    }

    /// Link to every Bridge on the Plex account this computer isn't linked
    /// to yet, and drop links to Bridges that left it. A Bridge paired with
    /// a code that went quiet gives way to one of the same name linked by
    /// account. Gives the keys of the Bridges newly linked.
    pub fn account_links(&self, me: &super::account::Me, list: &[super::account::AccountDevice]) -> Vec<crate::remote::peer::auth::PeerKey> {
        use super::account::{self, Kind};
        let links = &self.wire.links;
        let now = self.now_s();
        // A code-paired Bridge counts only while it answers: one that lost
        // its half of the pairing is linked again by account.
        let answers = |p: &super::links::Paired| now - p.paired_at < ONLINE_S || self.seen(&p.id).last_seen.is_some_and(|t| now - t < ONLINE_S);
        let heard = |p: &super::links::Paired| self.seen(&p.id).last_seen.is_some();
        let Some(plan) = account::plan_heard(Kind::Bridge, me, list, &links.all(), &links.apart(), super::DEFAULT_RELAY, answers, heard) else { return Vec::new() };
        let mut changed = false;
        for id in &plan.drop {
            tracing::info!("A Bridge left the Plex account; its link is gone.");
            changed |= self.forget(id).is_ok();
        }
        let mut fresh = Vec::new();
        for w in &plan.add {
            match links.add_auto(w, self.now_s()) {
                Ok(()) => {
                    tracing::info!("Linked with a Bridge on the Plex account.");
                    fresh.push(w.key.clone());
                    changed = true;
                }
                Err(e) => tracing::warn!("couldn't link with a Bridge on the Plex account: {e}"),
            }
        }
        for id in account::replaced(&links.all(), |id| self.seen(id).last_seen, self.now_s()) {
            tracing::info!("A Bridge paired with a code went quiet and is linked by account now; the old pairing is gone.");
            changed |= self.forget(&id).is_ok();
        }
        if changed {
            self.links_changed.notify_one();
        }
        fresh
    }

    /// Bring in my listening: handed to a paired Bridge that can run it.
    pub fn set_waves(&self, w: Waves) {
        let n = self.waves_changed.clone();
        w.set_on_change(Arc::new(move || n.notify_one()));
        *self.waves.write() = Some(w);
    }

    /// Send the Bridge Bring in my listening's plan (when it changed since
    /// the last one, or `always`): to the Bridge that has the waves, else
    /// the first one answering that can run them.
    pub async fn send_waves_plan(&self, always: bool) {
        let Some(w) = self.waves.read().clone() else { return };
        let now = self.now_s();
        let links = self.wire.links.links();
        let held = w.lease().and_then(|l| links.iter().find(|x| x.id == l.link).cloned());
        let link = held.or_else(|| {
            links.iter().find(|l| {
                let s = self.seen(&l.id);
                s.waves && s.last_seen.is_some_and(|t| now - t < ONLINE_S)
            }).cloned()
        });
        let Some(link) = link else { return };
        let name = self.wire.links.all().into_iter().find(|p| p.id == link.id).map(|p| p.name).unwrap_or_default();
        let mut plan = match w.bridge_plan(&link.id, &name).await {
            Ok(Some(p)) => p,
            Ok(None) => return,
            Err(e) => {
                tracing::warn!("bring in my listening: {e}");
                return;
            }
        };
        if !self.d.lidarr.is_owner() {
            // Someone else is signed in here: the Bridge stops, and gets
            // nothing from their listening.
            plan.run = false;
            plan.albums.clear();
            plan.requested.clear();
            plan.edits.clear();
        }
        let Ok(json) = serde_json::to_string(&plan) else { return };
        if !always && self.sent_plan.lock().get(&link.id) == Some(&json) {
            return;
        }
        match self.wire.send(&link, &Msg::WavesPlan(Box::new(plan))).await {
            Ok(()) => {
                self.sent_plan.lock().insert(link.id.clone(), json);
            }
            Err(e) => tracing::info!("bring in my listening: the Bridge didn't get the plan: {e}"),
        }
        self.changed();
    }

    /// The release radar (set by the app).
    pub fn set_radar(&self, r: crate::radar::Radar) {
        *self.radar.write() = Some(r);
    }

    /// Send every answering Bridge that runs the daily look this device's
    /// radar plan, when it changed since the last one it got from here
    /// (kept across runs, so a device opened after a while doesn't bring an
    /// older plan back). One that was never on isn't sent at all: a new
    /// device not set up yet leaves the others' plan be. Only the owner's:
    /// someone else signed in here leaves the Bridge be.
    pub async fn send_radar_plan(&self) {
        let Some(r) = self.radar.read().clone() else { return };
        if !self.d.lidarr.is_owner() {
            return;
        }
        let now = self.now_s();
        let links: Vec<Link> = self
            .wire
            .links
            .links()
            .into_iter()
            .filter(|l| {
                let s = self.seen(&l.id);
                s.radar && s.last_seen.is_some_and(|t| now - t < ONLINE_S)
            })
            .collect();
        if links.is_empty() {
            return;
        }
        let plan = r.bridge_plan().await;
        let Ok(json) = serde_json::to_string(&plan) else { return };
        for link in links {
            let key = radar_sent_key(&link.id);
            let last: Option<crate::radar::bridge::RadarPlan> =
                self.d.db.read(|c| kv_get(c, &key)).ok().flatten().and_then(|s| serde_json::from_str(&s).ok());
            if last.as_ref() == Some(&plan) || (!plan.on && !last.as_ref().is_some_and(|l| l.on)) {
                continue;
            }
            match self.wire.send(&link, &Msg::RadarPlan(Box::new(plan.clone()))).await {
                Ok(()) => {
                    if let Err(e) = self.d.db.write(|c| kv_set(c, &key, &json)) {
                        tracing::debug!("release radar: {e}");
                    }
                }
                Err(e) => tracing::info!("release radar: the Bridge didn't get the plan: {e}"),
            }
        }
    }

    /// Tell the UI something changed (set by the app).
    pub fn set_notify(&self, f: Arc<dyn Fn() + Send + Sync>) {
        *self.notify.write() = Some(f);
    }

    /// Told when lyrics a Bridge transcribed were saved here (set by the app).
    pub fn set_on_lyrics(&self, f: OnLyrics) {
        *self.on_lyrics.write() = Some(f);
    }

    /// A paired Bridge that's answering does the background transcription
    /// (Lyrics for every song is on and its work is going), so this
    /// computer's background batch waits. An older Bridge, one not heard
    /// from lately, or one with a problem never holds it back.
    pub fn lyrics_takes_over(&self) -> bool {
        if !crate::settings::load(&self.d.db).bridge_lyrics {
            return false;
        }
        let now = self.now_s();
        self.wire.links.links().iter().any(|l| {
            let s = self.seen(&l.id);
            let busy_long = s.lyrics_busy_since.is_some_and(|t| now - t > BUSY_RELEASE_S);
            s.last_seen.is_some_and(|t| now - t < ONLINE_S)
                && !busy_long
                && s.status.and_then(|st| st.lyrics).is_some_and(|ly| ly.state.takes_over())
        })
    }

    /// Bridges answering whose Lyrics for every song is working.
    fn lyrics_links(&self) -> Vec<Link> {
        let now = self.now_s();
        self.wire
            .links
            .links()
            .into_iter()
            .filter(|l| {
                let s = self.seen(&l.id);
                s.last_seen.is_some_and(|t| now - t < ONLINE_S) && s.status.and_then(|st| st.lyrics).is_some_and(|ly| ly.state.takes_over())
            })
            .collect()
    }

    /// Playback moved on, on a device that can't write lyrics down itself:
    /// ask for the playing song and the next ones that have no lyrics here
    /// to be written down, so the words are there by the time each plays.
    /// A computer of the user's that's on and offers it (`computer`) is
    /// asked first, since it hears the voice apart and times words better;
    /// otherwise the Bridge. Sent when the playing or the next song wasn't
    /// asked lately, so one ask covers several songs.
    pub async fn want_lyrics(&self, playing: String, next: Vec<String>, computer: Option<&ComputerAsk>) -> WantedLyrics {
        let ids = super::lyrics::want_ids(std::iter::once(playing).chain(next).collect());
        let bridge = crate::settings::load(&self.d.db).bridge_lyrics && !self.lyrics_links().is_empty();
        if ids.is_empty() || (!bridge && computer.is_none()) {
            return WantedLyrics::default();
        }
        let ids = self.without_lyrics(ids).await;
        let now = self.now_s();
        let due = {
            let asked = self.asked_lyrics.lock();
            ids.iter().take(2).any(|id| asked.get(id).is_none_or(|at| now - at >= ASK_AGAIN_S))
        };
        if !due {
            return WantedLyrics::default();
        }
        if let Some(ask) = computer
            && ask(ids.clone()).await
        {
            self.note_asked(&ids);
            tracing::info!(songs = ids.len(), "asked a computer to write down lyrics");
            return WantedLyrics { ids, by_computer: true };
        }
        if bridge && self.send_want(&ids).await {
            self.note_asked(&ids);
            tracing::info!(songs = ids.len(), "asked the Bridge to write down lyrics");
            return WantedLyrics { ids, by_computer: false };
        }
        WantedLyrics::default()
    }

    /// A computer was asked for `ids` (the playing song first) a while ago.
    /// When the playing song's words came, it's working and nothing more is
    /// sent. When they didn't, it went off or can't: the Bridge is asked for
    /// the songs still without words (the playing one only while
    /// `still_playing`), whatever was asked lately. Gives the songs asked.
    pub async fn computer_fell_through(&self, ids: Vec<String>, still_playing: bool) -> Vec<String> {
        let ids = super::lyrics::want_ids(ids);
        let Some(first) = ids.first().cloned() else { return Vec::new() };
        if !crate::settings::load(&self.d.db).bridge_lyrics || self.lyrics_links().is_empty() {
            return Vec::new();
        }
        let left = self.without_lyrics(ids).await;
        if left.first() != Some(&first) {
            // The playing song has its words: the computer is on it.
            return Vec::new();
        }
        let left: Vec<String> = left.into_iter().filter(|id| still_playing || *id != first).collect();
        if left.is_empty() || !self.send_want(&left).await {
            return Vec::new();
        }
        self.note_asked(&left);
        tracing::info!(songs = left.len(), "asked the Bridge to write down lyrics a computer didn't");
        left
    }

    /// The songs with no lyrics on this device, in order.
    async fn without_lyrics(&self, ids: Vec<String>) -> Vec<String> {
        self.d
            .db
            .read_async(move |c| {
                let mut out = Vec::new();
                for id in ids {
                    if !crate::lyrics::transcribe::store::done(c, &id)? {
                        out.push(id);
                    }
                }
                Ok(out)
            })
            .await
            .unwrap_or_default()
    }

    /// The ask to every Bridge doing lyrics: whether any took it.
    async fn send_want(&self, ids: &[String]) -> bool {
        if ids.is_empty() {
            return false;
        }
        let msg = Msg::LyricsWant { ids: ids.to_vec() };
        let mut sent = false;
        for l in &self.lyrics_links() {
            sent |= self.wire.send(l, &msg).await.is_ok();
        }
        sent
    }

    fn note_asked(&self, ids: &[String]) {
        let now = self.now_s();
        let mut asked = self.asked_lyrics.lock();
        asked.retain(|_, at| now - *at < ASK_AGAIN_S);
        for id in ids {
            asked.insert(id.clone(), now);
        }
    }

    /// A Bridge was asked to write this song down lately and its words
    /// may still be coming ("Writing down the words").
    pub fn lyrics_asked(&self, track_id: &str) -> bool {
        let now = self.now_s();
        self.asked_lyrics.lock().get(track_id).is_some_and(|at| now - at < WRITING_S)
    }

    /// Send a Bridge the songs this computer has lyrics for, when the list
    /// changed since the last time (at most hourly) or `always`.
    async fn send_have_to(&self, link: &Link, always: bool) {
        if !crate::settings::load(&self.d.db).bridge_lyrics {
            return;
        }
        let (db, store) = (self.d.db.clone(), self.d.store.clone());
        let ids = match tokio::task::spawn_blocking(move || have_list(&db, &store)).await {
            Ok(Ok(ids)) => ids,
            _ => return,
        };
        let digest = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            ids.hash(&mut h);
            h.finish()
        };
        let now = self.now_s();
        let last = self.sent_have.lock().get(&link.id).copied();
        if !always && last.is_some_and(|(d, at)| d == digest || now - at < HAVE_EVERY_S) {
            return;
        }
        if self.wire.send(link, &Msg::LyricsHave { ids }).await.is_ok() {
            self.sent_have.lock().insert(link.id.clone(), (digest, now));
        }
    }

    fn changed(&self) {
        if let Some(f) = self.notify.read().clone() {
            f();
        }
    }

    fn now_s(&self) -> i64 {
        ((self.d.clock)() / 1000) as i64
    }

    fn seen(&self, id: &str) -> Seen {
        self.d.db.read(|c| kv_get(c, &seen_key(id))).ok().flatten().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    fn set_seen(&self, id: &str, f: impl FnOnce(&mut Seen)) {
        let mut s = self.seen(id);
        f(&mut s);
        if let Ok(json) = serde_json::to_string(&s) {
            let _ = self.d.db.write(|c| kv_set(c, &seen_key(id), &json));
        }
    }

    /// The route through the first Bridge that's answering (unless Lidarr
    /// from anywhere is off).
    pub(crate) fn route(&self) -> Option<Arc<dyn LidarrRoute>> {
        if !crate::settings::load(&self.d.db).bridge_lidarr {
            return None;
        }
        let now = self.now_s();
        let link = self.wire.links.links().into_iter().find(|l| self.seen(&l.id).last_seen.is_some_and(|t| now - t < ONLINE_S))?;
        let asks = self.seen(&link.id).asks;
        Some(Arc::new(BridgeRoute { wire: self.wire.clone(), link, pending: self.pending.clone(), asks }))
    }

    /// The staging folder the answering Bridge uses.
    fn home_staging(&self) -> Option<String> {
        let now = self.now_s();
        self.wire
            .links
            .links()
            .into_iter()
            .map(|l| self.seen(&l.id))
            .filter(|s| s.last_seen.is_some_and(|t| now - t < ONLINE_S))
            .find_map(|s| s.status.and_then(|st| st.staging_folder))
    }

    pub fn overview(&self) -> BridgeOverview {
        let now = self.now_s();
        let bridges = self
            .wire
            .links
            .all()
            .into_iter()
            .map(|p| {
                let s = self.seen(&p.id);
                BridgeInfo {
                    online: s.last_seen.is_some_and(|t| now - t < ONLINE_S),
                    id: p.id,
                    name: p.name,
                    version: p.version,
                    paired_at: p.paired_at,
                    last_seen: s.last_seen,
                    status: s.status,
                    music: s.music,
                    auto: p.auto,
                }
            })
            .collect();
        let pairing = self.pairing.lock().as_ref().map(|(p, _)| p.clone()).filter(|p| p.expires_at > now);
        BridgeOverview { bridges, pairing, queued: self.d.lidarr.queued_writes() }
    }

    // ------------------------------------------------------------ pairing

    /// Show a new pair code and wait (up to an hour) for a Bridge to use it.
    pub fn pair_start(self: &Arc<Self>, relay: Option<String>) -> AppResult<PairStart> {
        let code = PairCode::new(relay, self.now_s());
        let start = PairStart { code: code.text(), expires_at: i64::from(code.expires) };
        let (stop_tx, stop) = watch::channel(false);
        if let Some((_, old)) = self.pairing.lock().replace((start.clone(), stop_tx)) {
            let _ = old.send(true);
        }
        let me = self.clone();
        tokio::spawn(async move {
            if let Err(e) = me.wait_for_bridge(code, stop).await {
                tracing::info!("bridge pairing: {e}");
            }
            me.changed();
        });
        Ok(start)
    }

    pub fn pair_cancel(&self) {
        if let Some((_, stop)) = self.pairing.lock().take() {
            let _ = stop.send(true);
        }
    }

    async fn wait_for_bridge(self: &Arc<Self>, code: PairCode, mut stop: watch::Receiver<bool>) -> AppResult<()> {
        let relay_url = code.relay.clone().unwrap_or_else(|| super::DEFAULT_RELAY.to_string());
        let relay = self.d.relays.relay(&relay_url);
        let mut offer = Offer::new(code.clone(), &(self.d.name)());
        let topic = offer.listen_topic();
        loop {
            let mut rx = relay.subscribe(std::slice::from_ref(&topic), None).await.map_err(|e| AppError::Network(peer::relay_error(e)))?;
            loop {
                let left = (i64::from(code.expires) - self.now_s()).max(1) as u64;
                tokio::select! {
                    _ = stop.changed() => return Ok(()),
                    _ = tokio::time::sleep(Duration::from_secs(left)) => {
                        self.pairing.lock().take();
                        return Err(AppError::Invalid("The pair code expired.".into()));
                    }
                    ev = rx.recv() => match ev {
                        Some(RelayEvent::Message { body, .. }) => {
                            if let Some(((wtopic, wbody), paired)) = offer.answer(&body, (self.d.clock)()) {
                                self.wire.links.add(&paired.link, &paired.name, &paired.version, self.now_s())?;
                                self.welcomes.lock().insert(paired.link.id.clone(), (relay_url.clone(), wtopic, wbody));
                                self.pairing.lock().take();
                                self.links_changed.notify_one();
                                tracing::info!("Paired with a Bridge.");
                                return Ok(());
                            }
                        }
                        Some(RelayEvent::Open) => {}
                        None => break,
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    /// "Add the Bridge": enter the code a Bridge shows in its log. The
    /// Bridge answers only the first device to enter it; the name it gives
    /// is what Settings shows. Gives back that name.
    pub async fn join_bridge(&self, raw: &str) -> AppResult<String> {
        let code = PairCode::parse_bridge_made(raw).ok_or_else(|| {
            AppError::Invalid(if PairCode::parse(raw).is_some() {
                "That code is for starting a Bridge (BRIDGE_PAIR_CODE). Enter the code the Bridge shows in its log, which starts with PBB-.".into()
            } else {
                "That isn't a Bridge code. Copy it again from the Bridge's log: it starts with PBB-.".into()
            })
        })?;
        // A pasted code names its relay: only the default, the user's own, or
        // https to a public address, like any other link (never this computer
        // or the home network).
        let own = crate::settings::load(&self.d.db).listen_relay;
        if !crate::social::listen::invite::link_relay_ok(code.relay.as_deref(), &own) {
            return Err(AppError::Invalid(crate::social::listen::invite::UNSAFE_RELAY.into()));
        }
        let relay_url = code.relay.clone().unwrap_or_else(|| super::DEFAULT_RELAY.to_string());
        let relay = self.d.relays.relay(&relay_url);
        let (joining, (topic, body)) = Joining::start_to_bridge(code.clone(), &(self.d.name)(), super::VERSION, (self.d.clock)())?;
        let mut rx = relay.subscribe(&[joining.listen_topic()], None).await.map_err(|e| AppError::Network(peer::relay_error(e)))?;
        // Listening first, so the answer can't arrive before it.
        loop {
            match tokio::time::timeout(Duration::from_secs(10), rx.recv()).await {
                Ok(Some(RelayEvent::Open)) => break,
                Ok(Some(_)) => {}
                _ => return Err(AppError::Network("The relay didn't answer.".into())),
            }
        }
        relay.publish(&topic, &body).await.map_err(|e| AppError::Network(peer::relay_error(e)))?;
        let gave_up = tokio::time::Instant::now() + JOIN_WAIT;
        loop {
            match tokio::time::timeout_at(gave_up, rx.recv()).await {
                Ok(Some(RelayEvent::Message { body, .. })) if joining.is_welcome(&body, (self.d.clock)()) => {
                    let b = joining.finish(&body, (self.d.clock)())?;
                    self.wire.links.add(&b.link, &b.name, "", self.now_s())?;
                    self.links_changed.notify_one();
                    self.changed();
                    tracing::info!("Paired with a Bridge from its own code.");
                    return Ok(b.name);
                }
                Ok(Some(_)) => {}
                Ok(None) => {
                    rx = relay.subscribe(&[joining.listen_topic()], None).await.map_err(|e| AppError::Network(peer::relay_error(e)))?;
                }
                Err(_) => {
                    return Err(AppError::Network(
                        "The Bridge didn't answer. Check that it's running and that this is the newest code in its log (each one works once).".into(),
                    ));
                }
            }
        }
    }

    /// Forget a Bridge (and tell it to forget this desktop).
    pub async fn unpair(&self, id: &str) -> AppResult<()> {
        self.wire.links.unpaired(id);
        if let Some(link) = self.wire.links.link(id) {
            let _ = tokio::time::timeout(Duration::from_secs(10), self.wire.send(&link, &Msg::Unpair)).await;
        }
        self.forget(id)
    }

    fn forget(&self, id: &str) -> AppResult<()> {
        if let Some(stop) = self.listeners.lock().remove(id) {
            let _ = stop.send(true);
        }
        if let Some(w) = self.waves.read().clone() {
            // Its waves come back to this computer.
            let id = id.to_string();
            tokio::spawn(async move {
                if let Err(e) = w.bridge_gone(&id).await {
                    tracing::warn!("bring in my listening: {e}");
                }
            });
        }
        self.wire.links.remove(id)?;
        let _ = self.d.db.write(|c| {
            c.execute("DELETE FROM kv WHERE key = ?1", [seen_key(id)])?;
            Ok(())
        });
        self.changed();
        Ok(())
    }

    // ------------------------------------------------------------ messages

    /// What the Bridge needs, read now: never stored on the relay unsealed.
    pub async fn config(&self) -> BridgeConfig {
        let s = crate::settings::load(&self.d.db);
        // Only the server's owner hands the Bridge Lidarr.
        let owner = self.d.lidarr.is_owner();
        let url = if !owner {
            String::new()
        } else if s.lidarr_url.trim().is_empty() {
            s.lidarr_away_url.clone()
        } else {
            s.lidarr_url.clone()
        };
        let plex_server = match &self.d.plex {
            Some(p) => p.machine_id().await,
            None => None,
        };
        // Never the account's own sign-in: only a server's own token, when
        // Plex gives it one (a server shared with this account).
        let server_only = match &self.d.plex {
            Some(p) => p.server_only_access().await.filter(|(m, _, _)| Some(m) == plex_server.as_ref()),
            None => None,
        };
        let prefs = owner
            .then(|| {
                let now = self.now_s() * 1000;
                self.d.db.write(|c| crate::import::server::prefs_now(c, &s, now)).unwrap_or_else(|_| (crate::import::server::Prefs::of(&s), 0))
            });
        BridgeConfig {
            desktop: (self.d.name)(),
            version: super::VERSION.to_string(),
            lidarr_url: url.clone(),
            // Only for an address the key was entered for on this computer
            // (not one that came from another device).
            lidarr_key: (owner && crate::keyhost::trusted(&self.d.db, crate::lidarr::KEY_ACCOUNT, &url, &[&s.lidarr_url, &s.lidarr_away_url]))
                .then(|| self.d.keys.get(crate::lidarr::KEY_ACCOUNT).ok().flatten().map(|t| t.expose().to_string()))
                .flatten(),
            plex_token: None,
            plex_server,
            plex_server_token: server_only.as_ref().map(|(_, t, _)| t.expose().to_string()),
            plex_connections: server_only.map(|(_, _, uris)| uris).unwrap_or_default(),
            staging_folder: s.lidarr_staging_folder,
            scan_after_import: s.lidarr_scan_after_import,
            free_staging: s.lidarr_free_staging,
            practice_until: s.lidarr_practice_until,
            upgrades_ask: s.upgrades_ask,
            lyrics: Some(s.bridge_lyrics),
            lyrics_hours: s.bridge_lyrics_hours,
            lyrics_twice: Some(s.transcribe_twice),
            utc_offset_s: crate::lidarr::waves::local_offset(&self.d.db, self.now_s()),
            lrclib: s.lyrics_lrclib,
            lidarr: Some(s.bridge_lidarr),
            device: self.d.plex.as_ref().map(|p| p.identity().client_id.clone()).unwrap_or_default(),
            import_at: prefs.as_ref().map_or(0, |p| p.1),
            import: prefs.map(|p| p.0),
        }
    }

    /// Send every Bridge the settings again (after a Lidarr or Plex change).
    pub async fn send_config(&self) {
        for link in self.wire.links.links() {
            self.send_config_to(&link, true).await;
        }
    }

    /// Send the settings when they changed since the last time (or `always`).
    async fn send_config_to(&self, link: &Link, always: bool) {
        let cfg = self.config().await;
        let Ok(json) = serde_json::to_string(&cfg) else { return };
        if !always && self.sent_config.lock().get(&link.id) == Some(&json) {
            return;
        }
        if self.wire.send(link, &Msg::Config(Box::new(cfg))).await.is_ok() {
            self.sent_config.lock().insert(link.id.clone(), json);
        }
    }

    pub async fn flush_entries(&self) {
        if !self.d.lidarr.is_owner() {
            return;
        }
        for link in self.wire.links.links() {
            let ob = Outbox::new(&self.d.db, &link.id);
            let Ok(batches) = ob.pending(&self.d.store, &[LIDARR.name()]) else { continue };
            for b in batches {
                if self.wire.send(&link, &Msg::Entries { entries: b.clone() }).await.is_ok() {
                    let _ = ob.mark(&b);
                } else {
                    break;
                }
            }
        }
    }

    pub async fn handle(&self, link: &Link, msg: Msg) {
        let now = self.now_s();
        self.set_seen(&link.id, |s| s.last_seen = Some(now));
        match msg {
            Msg::Hello { name, version, music, waves, radar, imports, asks, device } => {
                let mut learned = false;
                let _ = self.wire.links.update(&link.id, |p| {
                    p.name = name.chars().take(60).collect();
                    p.version = version.chars().take(20).collect();
                    if !p.auto && !device.is_empty() && device.len() <= 100 && p.device.as_deref() != Some(device.as_str()) {
                        p.device = Some(device);
                        learned = true;
                    }
                });
                if learned && let Some(f) = self.relook.read().clone() {
                    // A Bridge linked by account too goes now.
                    f();
                }
                self.set_seen(&link.id, |s| {
                    s.music = music;
                    s.waves = waves;
                    s.radar = radar;
                    s.imports = imports;
                    s.asks = asks;
                });
                if imports {
                    self.imports_news.notify_one();
                }
                self.send_config_to(link, true).await;
                self.flush_entries().await;
                self.send_have_to(link, true).await;
                if waves {
                    self.send_waves_plan(true).await;
                }
                if radar {
                    self.send_radar_plan().await;
                }
                self.changed();
            }
            // The owner's requests: someone else signed in here doesn't get them.
            Msg::RadarMade { .. } if !self.d.lidarr.is_owner() => {}
            Msg::RadarMade { records } => {
                match self.d.lidarr.adopt_requests(records).await {
                    Ok(0) => {}
                    Ok(n) => {
                        tracing::info!(requests = n, "new albums the Bridge asked for");
                        if let Some(r) = self.radar.read().clone() {
                            r.changed();
                        }
                    }
                    Err(e) => tracing::warn!("release radar: the Bridge's requests: {e}"),
                }
            }
            Msg::WavesProgress(p) => {
                self.set_seen(&link.id, |s| s.waves = true);
                let w = self.waves.read().clone();
                if let Some(w) = w {
                    match w.bridge_progress(&link.id, *p).await {
                        Ok(true) => self.send_waves_plan(true).await,
                        Ok(false) => {}
                        Err(e) => tracing::warn!("bring in my listening: {e}"),
                    }
                }
                self.changed();
            }
            Msg::Status(st) => {
                if self.seen(&link.id).status.and_then(|s| s.import) != st.import {
                    self.imports_news.notify_one();
                }
                self.set_seen(&link.id, |s| {
                    s.music = st.music;
                    s.status = Some(*st);
                    s.status_at = Some(now);
                    let busy = s.status.as_ref().and_then(|st| st.lyrics.as_ref()).is_some_and(|l| l.state == super::wire::LyricsState::Busy);
                    s.lyrics_busy_since = if busy { s.lyrics_busy_since.or(Some(now)) } else { None };

                });
                if self.seen(&link.id).waves {
                    self.send_waves_plan(false).await;
                }
                if self.seen(&link.id).radar {
                    self.send_radar_plan().await;
                }
                self.changed();
            }
            Msg::Entries { entries } => {
                // Shared Lidarr state, and lyrics the Bridge transcribed.
                if let Err(e) = self.d.store.merge(&entries, &[LIDARR.name(), TRANSCRIPTS.name()]) {
                    tracing::debug!("bridge entries: {e}");
                }
                let _ = Outbox::new(&self.d.db, &link.id).mark(&entries);
                if entries.get(TRANSCRIPTS.name()).is_some_and(|m| !m.is_empty()) {
                    self.apply_lyrics().await;
                }
            }
            Msg::Answer { id, status, body } => self.pending.resolve(id, Ok(route::response(status, &body))),
            Msg::ImportAnswer { id, body } => self.pending.resolve(id, Ok(crate::artistinfo::http::HttpResponse { status: 200, body: body.into(), ..Default::default() })),
            Msg::Failed { id, message } => self.pending.resolve(id, Err(message)),
            Msg::Unpair => {
                tracing::info!("A Bridge unpaired itself.");
                self.wire.links.unpaired(&link.id);
                let _ = self.forget(&link.id);
            }
            Msg::Config(_) | Msg::Get { .. } | Msg::Write { .. } | Msg::Ask { .. } | Msg::WavesPlan(_) | Msg::RadarPlan(_) | Msg::Import { .. } | Msg::LyricsHave { .. } | Msg::LyricsWant { .. } => {}
            // Device link messages and kinds from a newer build.
            Msg::SyncHello(_) | Msg::SyncDiff { .. } | Msg::SyncWant { .. } | Msg::SyncEntries { .. } | Msg::SyncCopyWant { .. } | Msg::SyncCopy { .. } | Msg::SyncBye | Msg::Unknown => {}
        }
    }

    /// Lyrics from a Bridge into this device's tables (the user's own
    /// lyrics win, then the bigger model, then the newest).
    async fn apply_lyrics(&self) {
        let db = self.d.db.clone();
        match self.d.store.run(move |st| crate::sync::transcripts::apply(st, &db)).await {
            Ok(changed) if !changed.is_empty() => {
                tracing::info!(songs = changed.len(), "lyrics from the Bridge");
                if let Some(f) = self.on_lyrics.read().clone() {
                    f(changed);
                }
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("lyrics from the Bridge not applied: {e}"),
        }
    }

    /// Listeners for every link, shared changes out, messages in. Runs for
    /// the life of the app.
    pub async fn run(self: Arc<Self>) {
        let Some(mut rx) = self.rx.lock().take() else { return };
        let mut changes = self.d.store.subscribe();
        let mut dirty: Option<tokio::time::Instant> = None;
        let mut radar_at: Option<tokio::time::Instant> = None;
        // Lidarr and Plex settings changed here reach the Bridges within minutes.
        let mut settings = tokio::time::interval(Duration::from_secs(5 * 60));
        settings.tick().await;
        loop {
            for link in self.wire.links.links() {
                let mut l = self.listeners.lock();
                if !l.contains_key(&link.id) {
                    let (stop_tx, stop) = watch::channel(false);
                    l.insert(link.id.clone(), stop_tx);
                    tokio::spawn(peer::listen(self.wire.clone(), link, self.tx.clone(), stop));
                }
            }
            let flush_at = dirty.map(|d| d + SETTLE);
            tokio::select! {
                Some(inc) = rx.recv() => match inc {
                    Incoming::Opened(id) => {
                        let w = self.welcomes.lock().remove(&id);
                        if let Some((relay, topic, body)) = w {
                            if let Err(e) = self.d.relays.relay(&relay).publish(&topic, &body).await {
                                tracing::info!("bridge pairing: {}", peer::relay_error(e));
                            }
                            self.changed();
                        } else {
                            // Paired from the Bridge's own code and never heard from:
                            // its hello went out before this end listened, so send
                            // the settings and it says hello again.
                            if self.seen(&id).last_seen.is_none()
                                && let Some(link) = self.wire.links.link(&id)
                            {
                                self.send_config_to(&link, true).await;
                            }
                            // Back in touch after a while: the Bridge running the waves
                            // says how they went. A relay that just reconnected sends
                            // the plan only when it changed.
                            let quiet = self.seen(&id).last_seen.is_none_or(|t| self.now_s() - t >= ONLINE_S);
                            self.send_waves_plan(quiet).await;
                        }
                    }
                    Incoming::Msg(id, msg) => {
                        if let Some(link) = self.wire.links.link(&id) {
                            self.handle(&link, msg).await;
                        }
                    }
                },
                _ = self.links_changed.notified() => {}
                _ = self.waves_changed.notified() => self.send_waves_plan(false).await,
                _ = settings.tick() => {
                    for link in self.wire.links.links() {
                        self.send_config_to(&link, false).await;
                        self.send_have_to(&link, false).await;
                    }

                    self.send_waves_plan(false).await;
                    self.send_radar_plan().await;
                }
                c = changes.recv() => {
                    let ns = c.map(|c| c.namespaces).unwrap_or_default();
                    if ns.iter().any(|n| n == LIDARR.name()) && !self.wire.links.all().is_empty() {
                        dirty.get_or_insert_with(tokio::time::Instant::now);
                    }
                    // Several follows in a row go in one plan.
                    if ns.iter().any(|n| n == FOLLOWS.name()) {
                        radar_at.get_or_insert_with(|| tokio::time::Instant::now() + RADAR_SETTLE);
                    }
                }
                _ = async { if let Some(t) = radar_at { tokio::time::sleep_until(t).await } else { std::future::pending::<()>().await } } => {
                    radar_at = None;
                    self.send_radar_plan().await;
                }
                _ = async { if let Some(t) = flush_at { tokio::time::sleep_until(t).await } else { std::future::pending::<()>().await } } => {
                    dirty = None;
                    self.flush_entries().await;
                }
            }
        }
    }
}

/// The connected account's page and sign-in, by way of a Bridge.
#[async_trait::async_trait]
impl crate::import::server::device::Courier for Desktop {
    fn known(&self) -> bool {
        // Just after the start, or offline, whose server it is isn't known.
        self.d.lidarr.is_owner() || self.d.plex.as_ref().is_none_or(|p| p.owns_current_server_now().is_some())
    }

    fn hidden(&self, link: &str) -> bool {
        !self.d.lidarr.is_owner() && self.wire.links.link(link).is_some()
    }

    fn hiding(&self) -> bool {
        !self.d.lidarr.is_owner() && !self.wire.links.all().is_empty()
    }

    fn sides(&self) -> Vec<crate::import::server::device::Side> {
        // Only the owner's likes and playlists are the Bridge's to write.
        if !self.d.lidarr.is_owner() {
            return Vec::new();
        }
        let now = self.now_s();
        self.wire
            .links
            .all()
            .into_iter()
            .filter_map(|p| {
                let s = self.seen(&p.id);
                let last = s.last_seen?;
                s.imports.then(|| crate::import::server::device::Side {
                    link: p.id,
                    name: p.name,
                    last_heard: last * 1000,
                    said_at: s.status_at.unwrap_or(0) * 1000,
                    online: now - last < ONLINE_S,
                    line: s.status.and_then(|st| st.import),
                })
            })
            .collect()
    }

    async fn ask(&self, link: &str, ask: crate::import::server::Request) -> Result<serde_json::Value, crate::import::server::device::Miss> {
        use crate::import::server::device::Miss;
        let Some(link) = self.wire.links.link(link) else { return Err(Miss::NotSent("Your server isn't linked any more.".into())) };
        let route = BridgeRoute { wire: self.wire.clone(), link, pending: self.pending.clone(), asks: false };
        let r = route.import(ask).await?;
        serde_json::from_slice(&r.body).map_err(|_| Miss::Refused("Your server's answer couldn't be read.".into()))
    }

    fn note(&self, link: &str, line: Option<crate::import::server::Line>) {
        self.set_seen(link, |s| s.status.get_or_insert_default().import = line);
        self.changed();
    }

    async fn news(&self) {
        self.imports_news.notified().await;
    }
}
