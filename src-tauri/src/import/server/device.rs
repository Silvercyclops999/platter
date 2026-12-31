//! A device's half: hands the account's sign-in to a Bridge that can keep
//! it in step, then shows the Bridge's page and passes on what's pressed.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::{AWAY_KEY, BROUGHT_KEY, COMES_KEY, FOLLOW_PREFIX, FoundFollow, GOOD_FOR_MS, Handover, Kept, Line, Request};
use crate::db::DbHandle;
use crate::db::store::{kv_get, kv_set};
use crate::error::{AppError, AppResult};
use crate::import::account::{AccountImport, EVENT, State};
use crate::import::bring::{Ask, Bring};
use crate::plex::state::EventSink;
use crate::social::follows::FollowedArtist;

/// A handover sent and not answered yet (JSON [`Pending`]).
const PENDING_KEY: &str = "import.device.pending";
/// Why the last one was refused, and when (JSON [`Refused`]).
const REFUSED_KEY: &str = "import.device.refused";
/// The Bridge's page as last seen (JSON [`Page`]).
const PAGE_KEY: &str = "import.device.page";
/// How long the page is shown again without asking the Bridge: each ask
/// takes from the relay's daily allowance, and the Bridge looks for changes
/// about this often. Sooner while it reads, and at once after a read.
const PAGE_FOR_MS: i64 = 10 * 60 * 1000;
const READING_FOR_MS: i64 = 30 * 1000;
const PICKING_FOR_MS: i64 = 2 * 60 * 1000;
/// After no answer, the last page is shown for this long.
const MISSED_FOR_MS: i64 = 90 * 1000;
/// A refused handover is tried again after this long, or after a new sign-in.
const REFUSED_FOR_MS: i64 = 6 * 60 * 60 * 1000;
/// One nobody answered.
const UNANSWERED_FOR_MS: i64 = 60 * 60 * 1000;
const RESEND_AFTER_MS: i64 = 3 * 60 * 1000;
/// The account card waits this long for the Bridge before showing what's known.
const CARD_WAIT: Duration = Duration::from_secs(4);
/// Until it's known whose server it is.
const LOOK_SOON: Duration = Duration::from_secs(15);
/// Between two looks at whether there's something to do.
const LOOK_EVERY: Duration = Duration::from_secs(5 * 60);
/// A Bridge quiet for longer than this is said to be.
pub const SILENT_MS: i64 = 24 * 60 * 60 * 1000;
/// A playlist's missing songs are asked for again after this long.
const SONGS_FOR_MS: i64 = 6 * 60 * 60 * 1000;

/// A Bridge, as this device last heard from it.
#[derive(Debug, Clone, PartialEq)]
pub struct Side {
    pub link: String,
    pub name: String,
    /// Unix ms.
    pub last_heard: i64,
    /// When it last said whether it keeps an account (unix ms).
    pub said_at: i64,
    /// Heard from lately enough to answer.
    pub online: bool,
    /// The account it keeps in step.
    pub line: Option<Line>,
}

/// Why an ask came to nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Miss {
    /// It never left this device.
    NotSent(String),
    /// Sent, and no answer: the Bridge may have it.
    NoAnswer,
    /// The Bridge said no.
    Refused(String),
}

impl From<Miss> for AppError {
    fn from(m: Miss) -> Self {
        match m {
            Miss::NotSent(m) => AppError::Network(m),
            Miss::NoAnswer => AppError::Network("Your server didn't answer in time.".into()),
            Miss::Refused(m) => AppError::Invalid(m),
        }
    }
}

/// The linked Bridges that can keep an account in step.
#[async_trait]
pub trait Courier: Send + Sync {
    /// Whether [`Self::sides`] is the whole truth. False while it isn't
    /// known yet whether the Bridges are this user's to ask.
    fn known(&self) -> bool;
    /// Whether that Bridge is linked and only left out of [`Self::sides`]
    /// because the server in use now isn't this user's.
    fn hidden(&self, link: &str) -> bool;
    /// Whether some linked Bridge is left out of [`Self::sides`] that way.
    fn hiding(&self) -> bool;
    fn sides(&self) -> Vec<Side>;
    async fn ask(&self, link: &str, ask: Request) -> Result<Value, Miss>;
    /// What a Bridge just answered about holding the account, ahead of its
    /// next status.
    fn note(&self, link: &str, line: Option<Line>);
    /// Waits until one of them said something about the account.
    async fn news(&self);
}

/// Who this device is in Plex: the user, and the server it uses.
#[async_trait]
pub trait Me: Send + Sync {
    async fn plex(&self) -> Option<(String, String)>;
}

/// The app's.
pub struct PlexMe(pub crate::plex::PlexState);

#[async_trait]
impl Me for PlexMe {
    async fn plex(&self) -> Option<(String, String)> {
        let server = self.0.machine_id().await?;
        let token = self.0.account_token().await?;
        Some((self.0.plex_tv().user(&token).await.ok()?.uuid, server))
    }
}

/// Follows an artist in Platter ([`crate::social::Social::follow_sure`]).
pub type Follow = Arc<dyn Fn(FollowedArtist) -> AppResult<bool> + Send + Sync>;

pub struct DeviceDeps {
    pub db: DbHandle,
    pub account: AccountImport,
    pub bring: Bring,
    pub courier: Arc<dyn Courier>,
    pub me: Arc<dyn Me>,
    pub shared: crate::lidarr::shared::Shared,
    pub follow: Follow,
    pub events: Arc<dyn EventSink>,
    /// Unix ms.
    pub clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Pending {
    id: String,
    link: String,
    until: i64,
    /// The sign-in it's about.
    signed_in_at: i64,
    /// When it was last sent, and how often.
    at: i64,
    sent: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Refused {
    why: String,
    at: i64,
    /// The sign-in it was about.
    signed_in_at: i64,
    /// How long until it's tried again (ms). With no `why` (nobody
    /// answered), sooner once the Bridge is heard from.
    wait: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Page {
    at: i64,
    /// What the Bridge's status said of the account then: anything else
    /// since, and the page is asked for again.
    line: Option<Line>,
    view: Value,
}

#[derive(Clone)]
pub struct AtServer(pub(super) Arc<Inner>);

pub(super) struct Inner {
    pub(super) d: DeviceDeps,
    /// One handover at a time.
    turn: tokio::sync::Mutex<()>,
    /// One ask for the page at a time.
    asking: tokio::sync::Mutex<()>,
    /// When the page was last asked for in vain.
    missed: Mutex<Option<i64>>,
    pub(super) wake: Notify,
}

impl AtServer {
    pub fn new(d: DeviceDeps) -> Self {
        Self(Arc::new(Inner { d, turn: Default::default(), asking: Default::default(), missed: Default::default(), wake: Notify::new() }))
    }

    fn now(&self) -> i64 {
        (self.0.d.clock)()
    }

    fn kept<T: serde::de::DeserializeOwned + Default>(&self, key: &str) -> T {
        self.0.d.db.read(|c| super::kv_json(c, key)).unwrap_or_default()
    }

    fn keep<T: Serialize>(&self, key: &str, v: &T) -> AppResult<()> {
        let json = super::json(v)?;
        self.0.d.db.write(|c| kv_set(c, key, &json))
    }

    fn drop_key(&self, key: &str) {
        let _ = self.0.d.db.write(|c| Ok(c.execute("DELETE FROM kv WHERE key = ?1", [key])?));
    }

    /// The Bridge that keeps the account in step.
    pub fn holder(&self) -> Option<Side> {
        self.0.d.courier.sides().into_iter().filter(|s| s.line.is_some()).max_by_key(|s| s.last_heard)
    }

    /// Whether one could take it now.
    fn able(&self) -> Option<Side> {
        self.holder().filter(|s| s.online).or_else(|| self.0.d.courier.sides().into_iter().find(|s| s.online))
    }

    fn away(&self) -> bool {
        self.0.d.db.read(|c| kv_get(c, AWAY_KEY)).ok().flatten().is_some()
    }

    fn set_away(&self, on: bool) {
        if on == self.away() {
            return;
        }
        let r = self.0.d.db.write(|c| if on { kv_set(c, AWAY_KEY, "1") } else { crate::import::bring::server_gone(c) });
        if let Err(e) = r {
            tracing::warn!("connected account: {e}");
        }
        if !on {
            self.drop_key(PAGE_KEY);
        }
    }

    /// Everything there is to do now: finish or start a handover, and take
    /// the follows the Bridge found.
    pub async fn keep_up(&self) {
        // On a server that isn't this user's, the Bridges are only out of
        // sight: one holding the account still does, and the data download
        // here mustn't start counting again.
        if !self.0.d.courier.known() || self.0.d.courier.hiding() {
            return;
        }
        self.set_away(self.holder().is_some() || self.pending().is_some());
        self.tell_brought();
        if let Err(e) = self.hand_over().await {
            tracing::info!("connected account: not handed to the server: {}", e.message());
        }
        // Another device handed it over: nothing goes on for it here.
        if self.holder().is_some() && self.pending().is_none() && self.0.d.account.sign_in_kept().is_none() {
            self.leave().await;
            // A data download here mustn't do again what the server did.
            if self.0.d.db.read(crate::import::bring::server_unknown).unwrap_or(false) {
                self.page().await;
            }
        }
        self.comes_over().await;
        self.take_follows();
    }

    /// Tells the user's other devices that the account came over.
    fn tell_brought(&self) {
        let shared = &self.0.d.shared;
        if self.0.d.db.read(|c| crate::import::bring::is_brought(c, super::SOURCE)).unwrap_or(false)
            && shared.get::<bool>(BROUGHT_KEY).is_none()
            && let Err(e) = shared.put(BROUGHT_KEY, &true)
        {
            tracing::warn!("connected account: {e}");
        }
    }

    async fn leave(&self) {
        if let Err(e) = self.0.d.bring.leave_to_server().await {
            tracing::warn!("connected account: its albums are still on the queue here: {}", e.message());
        }
    }

    fn pending(&self) -> Option<Pending> {
        Some(self.kept::<Pending>(PENDING_KEY)).filter(|p| !p.id.is_empty())
    }

    /// The handover came to nothing: this device goes on by itself.
    fn drop_pending(&self) {
        self.drop_key(PENDING_KEY);
        self.0.d.account.hold(false);
        self.set_away(self.holder().is_some());
    }

    /// Hands the sign-in to a Bridge that can have it. Returns whether a
    /// Bridge keeps the account in step now.
    pub async fn hand_over(&self) -> AppResult<bool> {
        let _one = self.0.turn.lock().await;
        let d = &self.0.d;
        let signed = d.account.sign_in_kept();
        let mut pending = self.pending();
        if let (Some(p), Some((_, _, at))) = (&pending, &signed)
            && p.signed_in_at != *at
        {
            // Signed in again since. The Bridge keeps the newer of the two.
            self.drop_pending();
            pending = None;
        }
        if let Some(p) = &pending {
            // Its status says it took this one: only the answer was lost.
            let side = d.courier.sides().into_iter().find(|s| s.link == p.link);
            if side.as_ref().and_then(|s| s.line.as_ref()).is_some_and(|l| l.taken == p.id) {
                self.handed_over(p.signed_in_at).await;
                return Ok(true);
            }
            // It can't be taken any more, and it said since that it wasn't.
            // One that isn't heard from again is given a day.
            let late = p.until + 60_000;
            if side.map_or(!d.courier.hidden(&p.link), |s| s.said_at > late) || self.now() > late + SILENT_MS {
                self.drop_pending();
                self.keep(REFUSED_KEY, &Refused { why: String::new(), at: self.now(), signed_in_at: p.signed_in_at, wait: UNANSWERED_FOR_MS })?;
                return Ok(false);
            }
            d.account.hold(true);
            // Sent once more in case it got lost, not over and over.
            if p.sent > 1 || self.now() > p.until || self.now() - p.at < RESEND_AFTER_MS {
                return Ok(false);
            }
        }
        let Some((client_id, refresh, signed_in_at)) = signed else {
            return Ok(self.holder().is_some());
        };
        let now = self.now();
        let (prefs, prefs_at) = d.db.write(|c| super::prefs_now(c, &crate::settings::load(&d.db), now))?;
        let Some(to) = self.able().filter(|_| prefs.keep || self.holder().is_some()) else { return Ok(false) };
        let refused: Refused = self.kept(REFUSED_KEY);
        let again = refused.why.is_empty() && to.last_heard > refused.at;
        if pending.is_none() && refused.at > 0 && !again && refused.signed_in_at == signed_in_at && self.now() - refused.at < refused.wait {
            return Ok(false);
        }
        let Some((plex_user, plex_server)) = d.me.plex().await else { return Ok(false) };
        let (p, kept) = {
            // Nothing is sent from here between what's told and stepping aside.
            let _quiet = d.bring.quiet().await;
            // The Bridge isn't told to do what another device did since.
            let _ = self.comes_at();
            // What's still on its way to the server goes first.
            let Some(kept): Option<Kept> = d.db.read_async(super::kept).await? else { return Ok(false) };
            // A read under way finishes first: it may be renewing the sign-in.
            if !d.account.hold(true) {
                return Ok(false);
            }
            let mut p = pending.unwrap_or_else(|| Pending {
                id: crate::remote::peer::auth::hex(&crate::social::listen::seal::random16()),
                link: to.link.clone(),
                until: self.now() + GOOD_FOR_MS,
                signed_in_at,
                ..Default::default()
            });
            (p.at, p.sent) = (self.now(), p.sent + 1);
            self.keep(PENDING_KEY, &p)?;
            self.set_away(true);
            (p, kept)
        };
        let handover = Handover { id: p.id.clone(), good_until: p.until, signed_in_at, client_id, refresh, plex_user, plex_server, prefs, prefs_at, kept };
        match d.courier.ask(&p.link, Request::Take { handover: Box::new(handover) }).await {
            Ok(v) if v.get("signedOut") == Some(&Value::Bool(true)) => {
                // The user signed out on another device since.
                if self.still(signed_in_at) {
                    d.account.sign_out();
                }
                self.drop_pending();
                self.emit();
                Ok(false)
            }
            Ok(_) => {
                d.courier.note(&p.link, Some(Line { taken: p.id.clone(), ..Default::default() }));
                self.handed_over(signed_in_at).await;
                Ok(true)
            }
            // The Bridge may have it. Nobody reads until that's known: its
            // next status says so, or its time runs out.
            Err(Miss::NoAnswer) => Ok(false),
            // This one didn't leave, but the one before did.
            Err(Miss::NotSent(_)) if p.sent > 1 => {
                self.keep(PENDING_KEY, &Pending { sent: 1, ..p })?;
                Ok(false)
            }
            Err(m) => {
                self.drop_pending();
                if let Miss::Refused(why) = &m {
                    // Plex may only be starting: that one passes.
                    let (why, wait) = if why == super::host::NO_PLEX { (String::new(), RESEND_AFTER_MS) } else { (why.clone(), REFUSED_FOR_MS) };
                    self.keep(REFUSED_KEY, &Refused { why, at: self.now(), signed_in_at, wait })?;
                    self.emit();
                }
                Err(m.into())
            }
        }
    }

    /// The sign-in made at `signed_in_at` is still the one here, and no
    /// newer one is being made.
    fn still(&self, signed_in_at: i64) -> bool {
        let a = &self.0.d.account;
        !matches!(a.status().state, State::SigningIn) && a.sign_in_kept().is_none_or(|s| s.2 == signed_in_at)
    }

    /// The Bridge has it: this device's copy goes. A sign-in made since, or
    /// being made, stays: signing in hands it over when it's done.
    async fn handed_over(&self, signed_in_at: i64) {
        let d = &self.0.d;
        if !self.still(signed_in_at) {
            return;
        }
        // It went along, so the Bridge brings it over.
        if self.comes_at().is_some() {
            if let Err(e) = d.shared.put(BROUGHT_KEY, &true) {
                tracing::warn!("connected account: {e}");
            }
            self.drop_key(COMES_KEY);
        }
        self.set_away(true);
        d.account.sign_out();
        d.account.hold(false);
        self.drop_key(PENDING_KEY);
        self.drop_key(REFUSED_KEY);
        self.drop_key(PAGE_KEY);
        *self.0.missed.lock() = None;
        self.leave().await;
        tracing::info!("connected account: the server keeps it in step now");
        self.emit();
    }

    /// The follows the Bridge found, into the synced list. Each is taken
    /// once, by whichever device sees it first, so an unfollow stays.
    fn take_follows(&self) {
        let shared = &self.0.d.shared;
        for (key, f) in shared.list::<FoundFollow>(FOLLOW_PREFIX) {
            if f.taken {
                continue;
            }
            match (self.0.d.follow)(f.artist.clone()) {
                Ok(_) => {
                    if let Err(e) = shared.put(&format!("{FOLLOW_PREFIX}{key}"), &FoundFollow { taken: true, ..f }) {
                        tracing::warn!("connected account: a follow is taken again later: {e}");
                    }
                }
                Err(e) => {
                    tracing::warn!("connected account: not followed: {e}");
                    break;
                }
            }
        }
    }

    fn emit(&self) {
        self.0.d.events.emit(EVENT, self.account_now());
    }

    // ------------------------------------------------------------ the page

    /// Asks the Bridge, and keeps the page it answers with.
    async fn ask(&self, r: Request) -> AppResult<Value> {
        let Some(to) = self.holder() else { return Err(AppError::Network("Your server isn't linked any more.".into())) };
        let v = self.0.d.courier.ask(&to.link, r).await?;
        if let Some(id) = v.get("clientId").and_then(Value::as_str) {
            // So this device can sign in again without asking for it.
            self.0.d.account.know_client_id(id);
        }
        if v.get("bring").is_some() {
            self.keep(PAGE_KEY, &Page { at: self.now(), line: self.holder().and_then(|s| s.line), view: v.clone() })?;
            *self.0.missed.lock() = None;
            let likes = v.pointer("/bring/summary/liked/total").and_then(Value::as_u64) > Some(0);
            let lists: Vec<String> = v.pointer("/bring/lists").and_then(Value::as_array).into_iter().flatten().filter_map(|l| Some(l.get("name")?.as_str()?.to_string())).collect();
            self.0.d.db.write_async(move |c| crate::import::bring::server_has(c, likes, &lists)).await?;
        }
        Ok(v)
    }

    /// The Bridge's page: a fresh one when the last is old and it answers.
    async fn page(&self) -> Option<Value> {
        let _one = self.0.asking.lock().await;
        let last: Page = self.kept(PAGE_KEY);
        let within = |at: i64, ms: i64| (0..ms).contains(&(self.now() - at));
        let account = last.view.get("account");
        let reading = account.and_then(|a| a.get("state")) == Some(&json!(State::Reading));
        // MusicBrainz is picking albums.
        let picking = last.view.pointer("/bring/albums").and_then(Value::as_array).is_some_and(|l| l.iter().any(|a| a.get("state") == Some(&json!("picking"))));
        // Its first read is still to come, which its status tells of too.
        let soon = self.holder().and_then(|s| s.line).is_some_and(|l| l.last_read.is_none() && !l.expired);
        let keep = if reading { READING_FOR_MS } else if picking || soon { PICKING_FOR_MS } else { PAGE_FOR_MS };
        let fresh = self.holder().and_then(|s| s.line) == last.line && within(last.at, keep);
        if !(fresh || self.0.missed.lock().is_some_and(|at| within(at, MISSED_FOR_MS))) {
            match self.ask(Request::View).await {
                Ok(v) => return Some(v),
                Err(e) => {
                    tracing::info!("connected account: the server's page: {}", e.message());
                    *self.0.missed.lock() = Some(self.now());
                }
            }
        }
        (!last.view.is_null()).then_some(last.view)
    }

    /// The connection for the page, from what's known here.
    fn account_now(&self) -> Value {
        let mut st = serde_json::to_value(self.0.d.account.status()).unwrap_or(Value::Null);
        let Some(side) = self.holder() else {
            let why = self.kept::<Refused>(REFUSED_KEY).why;
            if !why.is_empty() && self.0.d.account.sign_in_kept().is_some() {
                st["serverSaid"] = json!(why);
            }
            return st;
        };
        // Signing in again here, for the Bridge.
        if matches!(self.0.d.account.status().state, State::SigningIn) {
            return st;
        }
        let page: Page = self.kept(PAGE_KEY);
        if let Some(a) = page.view.get("account").filter(|a| a.is_object()) {
            st = a.clone();
        } else {
            st["state"] = json!(State::Connected);
        }
        let line = side.line.clone().unwrap_or_default();
        if line.expired {
            st["state"] = json!(State::Expired);
        }
        if line.last_read > st.get("lastRead").and_then(Value::as_i64) {
            st["lastRead"] = json!(line.last_read);
            if st["state"] == json!(State::Reading) {
                st["state"] = json!(State::Connected);
            }
        }
        st["server"] = json!({
            "name": side.name,
            "keeps": crate::settings::load(&self.0.d.db).streaming_recheck,
            "silentSince": (self.now() - side.last_heard > SILENT_MS).then_some(side.last_heard),
        });
        st
    }

    pub async fn account_status(&self) -> Value {
        if self.holder().is_some() {
            // An answer that takes longer is still kept for the next look.
            let me = self.clone();
            let page = tokio::spawn(async move { me.page().await });
            let _ = tokio::time::timeout(CARD_WAIT, page).await;
        }
        self.account_now()
    }

    /// Signs in here; a Bridge that can take it over gets it at once, else
    /// this device reads the account. Its likes and playlists come over by
    /// themselves either way.
    pub async fn sign_in(&self) -> AppResult<Value> {
        let st = self.0.d.account.sign_in().await;
        if st.state != State::Connected {
            return Ok(serde_json::to_value(st).unwrap_or(Value::Null));
        }
        if !self.signed_in().await? {
            let me = self.clone();
            tokio::spawn(async move { me.read_here().await });
        }
        Ok(self.account_now())
    }

    /// Just signed in: the music comes over by itself, unless another device
    /// brought it over before. Returns whether the Bridge does it; else this
    /// device reads the account.
    pub(super) async fn signed_in(&self) -> AppResult<bool> {
        let now = self.now().to_string();
        let elsewhere = self.0.d.shared.get::<bool>(BROUGHT_KEY).is_some();
        self.0
            .d
            .db
            .write_async(move |c| {
                if elsewhere || crate::import::bring::is_brought(c, super::SOURCE)? {
                    // One left by a sign-in before this.
                    c.execute("DELETE FROM kv WHERE key = ?1", [COMES_KEY])?;
                    return Ok(());
                }
                kv_set(c, COMES_KEY, &now)
            })
            .await?;
        Ok(self.hand_over().await.unwrap_or(false))
    }

    pub(super) async fn read_here(&self) {
        self.0.d.account.read().await;
        self.comes_over().await;
    }

    /// When the user signed in here to bring the account over, while that's
    /// still to do. Another device may have done it since: only that one knows
    /// what was taken off after, so it isn't done again.
    fn comes_at(&self) -> Option<i64> {
        let at = self.0.d.db.read(|c| kv_get(c, COMES_KEY)).ok().flatten()?;
        if self.0.d.shared.get::<bool>(BROUGHT_KEY).is_some() {
            self.drop_key(COMES_KEY);
            return None;
        }
        at.parse().ok()
    }

    /// Brings the account over here once it was read after the sign-in that
    /// asked for it, also when the first try at reading was cut off.
    async fn comes_over(&self) {
        let d = &self.0.d;
        let Some(asked) = self.comes_at() else { return };
        if self.away() || d.account.status().last_read.is_none_or(|at| at < asked) {
            return;
        }
        // Playlists of the same names are on the server, maybe from a device
        // that did this before: the page has a button for it.
        let done = match d.db.read_async(crate::import::bring::lists_there).await {
            Ok(true) => {
                self.drop_key(COMES_KEY);
                Ok(())
            }
            Ok(false) => self.adopt(super::SOURCE).await.map(|_| ()),
            Err(e) => Err(e),
        };
        if let Err(e) = done {
            // The next look around tries again.
            tracing::info!("bring over: {}", e.message());
            return;
        }
        self.emit();
    }

    pub async fn read(&self) -> AppResult<Value> {
        if self.holder().is_some() {
            self.ask(Request::Read).await?;
        } else {
            self.0.d.account.read().await;
        }
        Ok(self.account_now())
    }

    pub async fn cancel(&self) -> AppResult<Value> {
        self.0.d.account.cancel();
        if self.holder().is_some() && !matches!(self.0.d.account.status().state, State::SigningIn) {
            self.ask(Request::Stop).await?;
        }
        Ok(self.account_now())
    }

    pub async fn sign_out(&self) -> AppResult<Value> {
        let _one = self.0.turn.lock().await;
        if !self.0.d.courier.known() && self.away() {
            return Err(AppError::Network("Platter is still connecting to your server. Try again in a moment.".into()));
        }
        // Also one that may have it without having said so.
        let pending = self.pending();
        if let Some(link) = self.holder().map(|s| s.link).or(pending.map(|p| p.link)) {
            self.0.d.courier.ask(&link, Request::SignOut).await?;
            self.0.d.courier.note(&link, None);
        }
        self.drop_key(PENDING_KEY);
        self.drop_key(COMES_KEY);
        self.0.d.account.hold(false);
        self.0.d.account.sign_out();
        self.set_away(self.holder().is_some());
        self.emit();
        Ok(self.account_now())
    }

    /// The page: the Bridge's, with anything brought over from elsewhere on
    /// this device added.
    pub async fn bring_status(&self) -> AppResult<Value> {
        let view = if self.holder().is_some() { self.page().await } else { None };
        self.whole(view).await
    }

    async fn whole(&self, view: Option<Value>) -> AppResult<Value> {
        let here = serde_json::to_value(self.0.d.bring.status().await?).map_err(|e| AppError::Internal(e.to_string()))?;
        Ok(match view.and_then(|v| v.get("bring").cloned()) {
            Some(there) => together(there, here),
            None => here,
        })
    }

    /// A source read another way is brought over: the account by whoever
    /// keeps it in step.
    pub async fn adopt(&self, source: &str) -> AppResult<Value> {
        if source == super::SOURCE && self.holder().is_some() {
            let view = self.ask(Request::Adopt).await?;
            self.0.d.shared.put(BROUGHT_KEY, &true)?;
            return self.whole(Some(view)).await;
        }
        self.0.d.bring.adopt(source).await?;
        if source == super::SOURCE {
            self.drop_key(COMES_KEY);
        }
        self.tell_brought();
        self.bring_status().await
    }

    pub async fn get(&self, ask: Ask) -> AppResult<Value> {
        let Some(_) = self.holder() else {
            return serde_json::to_value(self.0.d.bring.get(ask).await?).map_err(|e| AppError::Internal(e.to_string()));
        };
        let view = self.ask(Request::Get { ask: ask.clone() }).await?;
        // What came from a file on this device is got from here.
        let more = !self.0.d.db.read_async(crate::import::bring::brought).await?.is_empty();
        if more && let Err(e) = self.0.d.bring.get(ask).await {
            tracing::info!("bring over: {}", e.message());
        }
        self.whole(Some(view)).await
    }

    pub async fn settle(&self, target: String, remove: bool) -> AppResult<Value> {
        if self.holder().is_some() && super::ours(&target) {
            let view = self.ask(Request::Settle { target, remove }).await?;
            return self.whole(Some(view)).await;
        }
        self.0.d.bring.settle(target, remove).await?;
        self.bring_status().await
    }

    /// A playlist's songs that aren't in the library yet: this device's own
    /// list, else the Bridge's (kept for a while).
    pub async fn waiting(&self, playlist_id: String) -> AppResult<Value> {
        let id = playlist_id.clone();
        let here = self.0.d.db.read_async(move |c| crate::import::bring::waiting_rows(c, &id)).await?;
        let to_json = |v: &Vec<crate::import::store::ImportedRow>| serde_json::to_value(v).map_err(|e| AppError::Internal(e.to_string()));
        if self.holder().is_none() {
            return to_json(&here);
        }
        // Only a playlist the Bridge brought over is asked about.
        let page: Page = self.kept(PAGE_KEY);
        let known = page.view.pointer("/bring/lists").and_then(Value::as_array).is_some_and(|l| {
            l.iter().any(|p| p.get("playlistId").and_then(Value::as_str) == Some(playlist_id.as_str()) && p.get("found") != p.get("total"))
        });
        if !known {
            return to_json(&here);
        }
        let key = format!("{PAGE_KEY}.songs.{playlist_id}");
        let last: Page = self.kept(&key);
        if (0..SONGS_FOR_MS).contains(&(self.now() - last.at)) && last.view.is_array() {
            return Ok(last.view);
        }
        match self.ask(Request::Waiting { playlist_id }).await {
            Ok(v) => {
                self.keep(&key, &Page { at: self.now(), line: None, view: v.clone() })?;
                Ok(v)
            }
            Err(_) if last.view.is_array() => Ok(last.view),
            Err(_) => to_json(&here),
        }
    }

    /// Looks for something to do for the life of the app.
    pub async fn run(self) {
        // A handover this device was closed in the middle of.
        if !self.kept::<Pending>(PENDING_KEY).id.is_empty() {
            self.0.d.account.hold(true);
        }
        let mut changes = self.0.d.shared.store().subscribe();
        loop {
            self.keep_up().await;
            let before = self.holder().and_then(|s| s.line);
            tokio::select! {
                _ = tokio::time::sleep(if self.0.d.courier.known() { LOOK_EVERY } else { LOOK_SOON }) => {}
                _ = self.0.wake.notified() => {}
                _ = self.0.d.courier.news() => {
                    if self.holder().and_then(|s| s.line) != before {
                        // The page someone is watching it read on.
                        if self.kept::<Page>(PAGE_KEY).view.pointer("/account/state") == Some(&json!(State::Reading)) {
                            self.page().await;
                        }
                        self.emit();
                    }
                }
                _ = async {
                    loop {
                        match changes.recv().await {
                            Ok(c) if !c.namespaces.iter().any(|n| n == crate::sync::store::LIDARR.name()) => {}
                            _ => break,
                        }
                    }
                } => tokio::time::sleep(Duration::from_secs(2)).await,
            }
        }
    }
}

/// Two pages as one: the Bridge's first, then what's only here.
fn together(mut there: Value, here: Value) -> Value {
    // The listening history is synced between devices, not with the Bridge.
    for k in ["plays", "playsSince"] {
        there["summary"][k] = here["summary"][k].clone();
    }
    if here.pointer("/summary/sources").and_then(Value::as_array).is_none_or(|s| s.is_empty()) {
        return there;
    }
    for (name, v) in here.as_object().into_iter().flatten() {
        match (name.as_str(), there.get_mut(name)) {
            ("lists" | "leaving", Some(Value::Array(a))) => a.extend(v.as_array().cloned().unwrap_or_default()),
            ("albums", Some(Value::Array(a))) => {
                let has: std::collections::HashSet<String> = a.iter().filter_map(|x| x.get("key")?.as_str().map(str::to_string)).collect();
                a.extend(v.as_array().into_iter().flatten().filter(|x| x.get("key").and_then(Value::as_str).is_none_or(|k| !has.contains(k))).cloned());
            }
            ("summary" | "progress", Some(t)) => add_up(t, v),
            _ => {}
        }
    }
    if let Ok(s) = serde_json::from_value::<crate::import::bring::Summary>(there["summary"].clone()) {
        there["summary"]["sentence"] = json!(crate::import::bring::sentence(&s));
    }
    there
}

/// Adds the numbers of `b` to those of `a`, inside too.
fn add_up(a: &mut Value, b: &Value) {
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, v) in b {
                match a.get_mut(k) {
                    Some(_) if k.starts_with("plays") => {}
                    Some(x) => add_up(x, v),
                    None => {
                        a.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => a.extend(b.iter().cloned()),
        (a @ Value::Number(_), Value::Number(b)) => *a = json!(a.as_u64().unwrap_or(0) + b.as_u64().unwrap_or(0)),
        _ => {}
    }
}
