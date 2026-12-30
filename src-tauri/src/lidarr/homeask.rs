//! Asking the home side for a whole job in one message.
//!
//! A device away from home reaches Lidarr through a relay that carries
//! small pieces, a few a minute. Sending a request step by step reads most
//! of Lidarr twice, which takes minutes that way. A home side that can (a
//! Bridge or a computer, said in its hello) does the whole thing next to
//! Lidarr instead, with the same code and every one of the same checks, and
//! sends back how it went. An older one still gets it step by step.
//!
//! The device keeps the request: the home side forgets it once it's
//! answered, apart from a short memory so an ask that comes twice is
//! answered again and not sent again.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use serde::{Deserialize, Serialize};

use super::Lidarr;
use super::api::{Album, HistoryItem, LidarrClient, LidarrRoute, QueueItem};
use super::mbpick::Want;
use super::modes::{ModeInputs, assign, library_artists};
use super::request::{Dest, RequestInput, RequestRecord, Speed, is_protected};
use super::status::RequestState;
use crate::artistinfo::http::HttpResponse;
use crate::error::{AppError, AppResult};

/// How long a whole request may take at the home side: every check, a
/// search of the indexers and the grab.
pub const SEND_WAIT: Duration = Duration::from_secs(150);
/// How long the device may take to work out who is protected.
const MODES_WAIT: Duration = Duration::from_secs(15);
/// Most history sent back for one album (the newest).
const KEEP_HISTORY: usize = 12;
/// Most notes a request brings along.
const KEEP_NOTES: usize = 20;
/// Requests remembered at the home side.
const REMEMBERED: usize = 20;

/// One whole job for the home side.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "camelCase")]
pub enum HomeAsk {
    /// Send one album's request to Lidarr.
    Send(Box<SendAsk>),
    /// Where one album stands.
    #[serde(rename_all = "camelCase")]
    Look { album_id: i64, release_group_id: String },
    /// Delete a download that waits for a hand import: the user tapped
    /// "Get another copy" (`another`).
    Another(super::another::AnotherAsk),
    /// From a newer build.
    #[serde(other)]
    Unknown,
}

/// In the answer to an ask from a newer build.
pub const TOO_OLD: &str = "too old for that";

impl HomeAsk {
    /// How long the answer may take.
    pub fn wait(&self) -> Duration {
        match self {
            HomeAsk::Send(_) => SEND_WAIT,
            _ => crate::homeside::route::ANSWER_WAIT,
        }
    }
}

/// A request as the home side needs it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendAsk {
    /// The request's id on the device, and which try this is: the same two
    /// again get the same answer.
    pub id: String,
    pub try_at: i64,
    pub release_group_id: String,
    pub title: String,
    pub artist: String,
    #[serde(default)]
    pub artist_id: Option<String>,
    #[serde(default)]
    pub artist_mbid: Option<String>,
    /// Lidarr's album, when an earlier try got that far.
    #[serde(default)]
    pub album_id: Option<i64>,
    /// Someone tapped the song and is waiting to hear it.
    #[serde(default)]
    pub quick: bool,
    /// Take the fastest good copy (the device's setting).
    #[serde(default)]
    pub fastest: bool,
    /// An earlier request of this device's for it failed.
    #[serde(default)]
    pub again: bool,
    /// The device's own library says the artist is protected (curated or
    /// unreleased files), which the home side may not know.
    #[serde(default)]
    pub protected: bool,
    /// What an earlier try of this request did: Platter added the artist
    /// for it (so nothing else of theirs may stay marked for download), and
    /// Lidarr had the album before it.
    #[serde(default)]
    pub added_artist: bool,
    #[serde(default)]
    pub had: bool,
    #[serde(default)]
    pub notes: Vec<String>,
}

/// How a whole request went: the request, or why it wasn't sent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Went {
    Sent(Box<RequestRecord>),
    #[serde(rename_all = "camelCase")]
    No { kind: String, message: String },
    /// The home side doesn't know enough yet: the device does it itself.
    Cant,
}

/// Where one album stands in Lidarr.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Standing {
    /// None: Lidarr doesn't have the album.
    pub album: Option<Album>,
    pub queue: Vec<QueueItem>,
    /// The queue was read (an empty one means nothing is in it).
    pub queue_read: bool,
    pub history: Vec<HistoryItem>,
    /// Its files, once it has some.
    pub files: Vec<String>,
}

/// What the home side answered lately.
pub(super) type Remembered = Arc<parking_lot::Mutex<VecDeque<((String, i64), RequestRecord)>>>;

/// How a clone of [`Lidarr`] works for another device.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct ForDevice {
    pub fastest: bool,
    pub again: bool,
    pub protected: bool,
}

fn error_of(kind: &str, message: String) -> AppError {
    match kind {
        "invalid" => AppError::Invalid(message),
        "notFound" => AppError::NotFound(message),
        "network" => AppError::Network(message),
        "auth" => AppError::Auth(message),
        _ => AppError::Server(message),
    }
}

pub(super) fn read<T: serde::de::DeserializeOwned>(r: HttpResponse) -> AppResult<T> {
    serde_json::from_slice(&r.body).map_err(|_| AppError::Network("The answer from home couldn't be read.".into()))
}

impl LidarrClient {
    /// Where one album stands: in one message from a home side that takes
    /// whole asks, else read by read.
    pub(super) async fn standing(&self, album_id: i64, rgid: &str) -> AppResult<Standing> {
        if let Some(r) = self.transport().ask(&HomeAsk::Look { album_id, release_group_id: rgid.to_string() }).await {
            return read(r?);
        }
        let Some(album) = self.album_by_release_group(rgid).await? else { return Ok(Standing::default()) };
        let ids = [album.id];
        let (queue, history) = futures::join!(self.queue(&ids), self.history(album.id));
        let queue_read = queue.is_ok();
        let mut history = history.unwrap_or_default();
        history.retain(|h| h.album_id.is_none_or(|a| a == album.id));
        history.truncate(KEEP_HISTORY);
        for h in &mut history {
            // Only why it failed: the rest has download links with keys in them.
            h.data = h.message().map(|m| serde_json::json!({ "message": super::recover::plain(&m) }));
        }
        let files = if album.statistics.as_ref().is_some_and(|s| s.track_file_count > 0) {
            self.track_files(album.id).await.unwrap_or_default().into_iter().map(|f| f.path).collect()
        } else {
            Vec::new()
        };
        let mut queue = queue.unwrap_or_default();
        queue.retain(|q| q.album_id == Some(album.id));
        // Only what's asked about: covers and the artist's page stay home.
        let album = Album { artist: None, images: Vec::new(), ..album };
        Ok(Standing { album: Some(album), queue, queue_read, history, files })
    }
}

impl Lidarr {
    /// Where one album stands, over the first route that answers; the one
    /// that did last time goes first. Reads only.
    pub(super) async fn look(&self, album_id: i64, rgid: &str) -> AppResult<Standing> {
        let mut routes = self.routes()?;
        let last = self.last_route.lock().map(|(r, _)| r);
        routes.sort_by_key(|r| Some(super::api::LidarrGet::route(r.as_ref())) != last);
        let mut first: Option<AppError> = None;
        for t in routes {
            match LidarrClient::new(t.clone()).standing(album_id, rgid).await {
                Ok(s) => {
                    self.reached(t.as_ref());
                    return Ok(s);
                }
                Err(e) => {
                    first.get_or_insert(e);
                }
            }
        }
        *self.last_route.lock() = None;
        Err(first.unwrap_or_else(|| AppError::Network(super::api::UNREACHABLE.into())))
    }

    /// Lidarr answered over this route.
    pub(super) fn reached(&self, r: &dyn LidarrRoute) {
        *self.last_route.lock() = Some((super::api::LidarrGet::route(r), r.pace()));
    }

    /// How often to look at a download someone waits for, the way Lidarr was
    /// last reached.
    pub(super) fn pace(&self) -> Duration {
        self.last_route.lock().map_or(super::api::LOOK_EVERY, |(_, p)| p)
    }

    /// Whether Lidarr was last reached through the relay, where every look
    /// costs messages.
    pub(super) fn far(&self) -> bool {
        self.pace() >= super::api::LOOK_EVERY_RELAY
    }

    /// A client for following requests. A home side that takes whole asks
    /// isn't asked for its status first: that would cost a message a look.
    pub(super) async fn follow_route(&self) -> AppResult<(LidarrClient, Arc<dyn LidarrRoute>)> {
        let (whole, own): (Vec<_>, Vec<_>) = self.routes()?.into_iter().partition(|r| r.whole_asks());
        let r = match (Self::connect_if_any(own).await, whole.into_iter().next()) {
            (Some(Ok(r)), _) => r,
            (_, Some(r)) => r,
            (Some(Err(e)), None) => return Err(e),
            (None, None) => return Err(AppError::Network(super::api::UNREACHABLE.into())),
        };
        self.reached(r.as_ref());
        Ok((LidarrClient::new(r.clone()), r))
    }

    async fn connect_if_any(routes: Vec<Arc<dyn LidarrRoute>>) -> Option<AppResult<Arc<dyn LidarrRoute>>> {
        if routes.is_empty() {
            return None;
        }
        Some(Self::connect(routes).await.map(|(_, _, r)| r))
    }

    /// Whether this device's library makes the artist (or the album)
    /// protected. None when it couldn't be worked out in time.
    async fn protected_here(&self, want: &Want, rgid: &str) -> Option<bool> {
        let now = (self.inner.clock)();
        if let Some((_, m)) = self.modes_cache.lock().as_ref().filter(|(at, _)| now - at < super::modes::MODES_TTL_S) {
            return Some(is_protected(m, want, rgid, None));
        }
        let work = async {
            let mut library = self.inner.db.read_async(library_artists).await.ok()?;
            let ids = futures::future::join_all(library.iter().map(|a| self.inner.artist_mbid.artist_mbid(&a.artist_id, &a.name))).await;
            for (a, m) in library.iter_mut().zip(ids) {
                a.mbid = m;
            }
            let modes = assign(&ModeInputs { library, prefs: self.artist_prefs(), ..Default::default() });
            Some(is_protected(&modes, want, rgid, None))
        };
        tokio::time::timeout(MODES_WAIT, work).await.ok().flatten()
    }

    /// Have the home side send `rec` whole, when Lidarr is reached through
    /// one that can. None: it's sent from here, step by step.
    pub(super) async fn send_at_home(&self, rec: &RequestRecord, want: &Want, speed: Speed) -> Option<AppResult<RequestRecord>> {
        if self.for_device.is_some() {
            return None;
        }
        if !self.routes().ok()?.iter().any(|r| r.whole_asks()) {
            return None;
        }
        // An address of its own that answers is quicker still.
        let (_, route) = self.follow_route().await.ok()?;
        if !route.whole_asks() {
            return None;
        }
        let protected = self.protected_here(want, &rec.release_group_id).await?;
        let again = self.records().iter().any(|r| r.id != rec.id && r.release_group_id == rec.release_group_id && r.lidarr_album_id.is_some() && !r.already_in_lidarr && !r.had);
        let ask = SendAsk {
            id: rec.id.clone(),
            try_at: rec.searched_at.unwrap_or(rec.created_at),
            release_group_id: rec.release_group_id.clone(),
            title: rec.title.clone(),
            artist: rec.artist.clone(),
            artist_id: rec.artist_id.clone(),
            artist_mbid: rec.artist_mbid.clone(),
            album_id: rec.lidarr_album_id,
            quick: speed == Speed::Quick,
            fastest: self.prefers_fastest(),
            again,
            protected,
            added_artist: rec.added_artist,
            had: rec.had,
            notes: rec.notes.clone(),
        };
        let started = tokio::time::Instant::now();
        let went = match route.ask(&HomeAsk::Send(Box::new(ask))).await? {
            Ok(r) => read::<Went>(r),
            Err(e) => Err(e),
        };
        tracing::info!(title = %rec.title, ms = started.elapsed().as_millis() as u64, ok = went.is_ok(), "lidarr request: sent whole through the home side");
        if matches!(went, Ok(Went::Cant)) {
            return None;
        }
        Some(went.and_then(|w| match w {
            // What the device knows about its request stays its own.
            Went::Sent(r) => Ok(RequestRecord {
                id: rec.id.clone(),
                release_group_id: rec.release_group_id.clone(),
                created_at: rec.created_at,
                auto: rec.auto,
                quick: rec.quick,
                artist_id: rec.artist_id.clone(),
                artist_mbid: rec.artist_mbid.clone(),
                cleared: rec.cleared.clone(),
                dropped: rec.dropped.clone(),
                bad: rec.bad.clone(),
                attempts: rec.attempts,
                ..*r
            }),
            Went::No { kind, message } => Err(error_of(&kind, message)),
            Went::Cant => Err(AppError::Network(super::api::UNREACHABLE.into())),
        }))
    }

    /// Take the fastest good copy: the setting, or the asking device's.
    pub(super) fn prefers_fastest(&self) -> bool {
        self.for_device.map_or_else(|| crate::settings::load(&self.inner.db).lidarr_prefer_fastest, |f| f.fastest)
    }

    /// The home side's end: do one whole job for a linked device, straight
    /// to Lidarr's own address. The answer's body is JSON.
    pub async fn answer_home(&self, ask: &HomeAsk) -> AppResult<HttpResponse> {
        let ok = |json: Result<Vec<u8>, serde_json::Error>| {
            json.map(|b| HttpResponse { status: 200, body: Bytes::from(b), ..Default::default() }).map_err(|e| AppError::Internal(e.to_string()))
        };
        match ask {
            HomeAsk::Look { album_id, release_group_id } => {
                let me = Lidarr { for_device: Some(ForDevice::default()), ..self.clone() };
                ok(serde_json::to_vec(&me.look(*album_id, release_group_id).await?))
            }
            HomeAsk::Send(a) => {
                if self.bridge_mode() && !self.has_shared_modes() {
                    return ok(serde_json::to_vec(&Went::Cant));
                }
                let went = match self.send_for_device(a).await {
                    Ok(r) => Went::Sent(Box::new(r)),
                    Err(e) => Went::No { kind: e.kind().to_string(), message: e.message() },
                };
                ok(serde_json::to_vec(&went))
            }
            HomeAsk::Another(a) => {
                let me = Lidarr { for_device: Some(ForDevice::default()), ..self.clone() };
                ok(serde_json::to_vec(&me.drop_for_device(a).await?))
            }
            HomeAsk::Unknown => Err(AppError::Invalid(format!("This one is {TOO_OLD}."))),
        }
    }

    async fn send_for_device(&self, a: &SendAsk) -> AppResult<RequestRecord> {
        let rgid = a.release_group_id.trim().to_ascii_lowercase();
        let long = |s: &str| s.len() > 500;
        if !crate::artistinfo::is_mbid(&rgid) || a.id.is_empty() || a.id.len() > 100 || long(&a.title) || long(&a.artist) {
            return Err(AppError::Invalid("That request wasn't readable.".into()));
        }
        let me = Lidarr { for_device: Some(ForDevice { fastest: a.fastest, again: a.again, protected: a.protected }), ..self.clone() };
        let _one = me.lock.lock().await;
        let key = (a.id.clone(), a.try_at);
        if let Some((_, r)) = self.remembered.lock().iter().find(|(k, _)| *k == key) {
            return Ok(r.clone());
        }
        let input = RequestInput {
            release_group_id: rgid.clone(),
            title: a.title.clone(),
            artist: a.artist.clone(),
            artist_id: a.artist_id.clone(),
            artist_mbid: a.artist_mbid.clone(),
            typed: None,
        };
        let mut rec = me.new_record(&input, rgid, false);
        rec.id = a.id.clone();
        rec.lidarr_album_id = a.album_id;
        rec.added_artist = a.added_artist;
        rec.had = a.had;
        rec.notes = a.notes.iter().take(KEEP_NOTES).cloned().collect();
        rec.quick = a.quick;
        let out = me.send_to(rec, &Dest::Library, if a.quick { Speed::Quick } else { Speed::Usual }).await?;
        if out.state == RequestState::Queued {
            // Not finished: the next try carries it on.
            return Ok(out);
        }
        let mut l = self.remembered.lock();
        l.push_back((key, out.clone()));
        while l.len() > REMEMBERED {
            l.pop_front();
        }
        Ok(out)
    }
}
