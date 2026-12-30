//! "Get another copy": a finished download Lidarr isn't sure about, and
//! wants someone to add by hand, holds its album up. Nothing is done about
//! it until the user taps the button. Then that one download goes (out of
//! Lidarr's queue and the download client, with its files), that copy is
//! blocklisted, and the album is looked for again with every check.
//!
//! The tap names the download it was shown for, so what goes is what the
//! user saw. A download that has moved on, holds other albums too, or isn't
//! this request's is left alone. Away from home the home side does it in one
//! message ([`HomeAsk::Another`]) and looks at Lidarr's queue again itself.

use serde::{Deserialize, Serialize};

use super::Lidarr;
use super::api::{HistoryItem, LidarrClient, LidarrGet, QueueItem, Route};
use super::homeask::{HomeAsk, TOO_OLD, read};
use super::request::{Dest, RequestRecord, SEARCH_PENDING, Speed};
use super::status::{RequestState, map_status};
use super::write::LidarrWriter;
use super::{failed, recover};
use crate::error::{AppError, AppResult};

pub const MOVED_ON: &str = "That download isn't waiting any more.";
pub const NOT_OURS: &str = "Lidarr had that download before you asked for the album, so Platter left it alone. Lidarr's Activity page has it.";
pub const SHARED: &str = "That download has other albums in it too, so Platter left it alone. Lidarr's Activity page has it.";
pub const TOO_LONG: &str = "Lidarr's queue is too long to look through. Its Activity page has the download.";
pub const OLD_HOME: &str = "Platter at home needs an update before it can do this from here. It works on your home network.";
pub const GONE: &str = "That copy is gone. Platter is looking for another.";
pub const PRACTICE: &str = "Practice mode is on, so Platter only noted what it would delete.";

/// One download to get rid of, as the home side is asked.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnotherAsk {
    pub album_id: i64,
    pub download_id: String,
    /// When the request went out. A download Lidarr got before that isn't
    /// the request's.
    pub since: i64,
    /// For the Changes log.
    pub title: String,
    pub artist: String,
}

/// What came of it. Not `there`: it had gone already (an answer that got
/// lost, or someone was quicker).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dropped {
    pub there: bool,
}

fn what(a: &AnotherAsk) -> String {
    format!("Deleted a download of {} by {} that Lidarr wanted added by hand", a.title, a.artist)
}

/// Nothing was deleted, for sure. Any other error may have come after it was.
fn refused(e: &AppError) -> bool {
    let m = e.message();
    [MOVED_ON, NOT_OURS, SHARED, OLD_HOME, PRACTICE, TOO_LONG].iter().any(|w| m.contains(w))
}

fn copy(q: &QueueItem) -> String {
    let name = q.title.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "The download".into());
    q.why().map_or(name.clone(), |w| format!("{name}: {w}"))
}

impl Lidarr {
    /// Delete one waiting download, as Lidarr's queue has it now. Runs next
    /// to Lidarr, and logs what it did there.
    pub(super) async fn drop_copy(&self, client: &LidarrClient, writer: &LidarrWriter, a: &AnotherAsk) -> AppResult<Dropped> {
        let (queue, total) = client.whole_queue().await?;
        let items: Vec<&QueueItem> = queue.iter().filter(|q| q.download_id.as_deref() == Some(a.download_id.as_str())).collect();
        if total > queue.len() as u64 {
            // Not all of it was read: what else is in the download can't be told.
            return Err(AppError::Invalid(TOO_LONG.into()));
        }
        if items.is_empty() {
            return Ok(Dropped { there: false });
        }
        if items.iter().any(|q| q.album_id != Some(a.album_id)) {
            return Err(AppError::Invalid(SHARED.into()));
        }
        let Some((q, id)) = items.iter().find_map(|q| q.id.filter(|_| q.import_blocked() || q.import_failed()).map(|id| (*q, id))) else {
            return Err(AppError::Invalid(MOVED_ON.into()));
        };
        if !failed::got_since(q, &client.history(a.album_id).await?, a.since) {
            return Err(AppError::Invalid(NOT_OURS.into()));
        }
        // Next to Lidarr its own practice mode counts too, whatever the
        // asking device has.
        if self.practice_active() {
            self.log_practice(&what(a).replacen("Deleted", "Would delete", 1), &copy(q), "Another copy looked for")?;
            return Err(AppError::Invalid(PRACTICE.into()));
        }
        writer.clear_failed(id).await?;
        tracing::info!(album = a.album_id, queue = id, title = %a.title, "lidarr request: deleted a download that waited for a hand import (asked)");
        if let Err(e) = self.log_change(&what(a), &copy(q), "Out of Lidarr's queue and the download client, that copy blocklisted, and another looked for", true, None) {
            tracing::warn!(album = a.album_id, error = %e, "lidarr request: deleted a download, and the changes log didn't take it");
        }
        Ok(Dropped { there: true })
    }

    /// The button: delete the download `id`'s request waits on, when it's
    /// still `download_id`, and get another copy.
    pub async fn another_copy(&self, id: &str, download_id: &str) -> AppResult<RequestRecord> {
        let _one = self.lock.lock().await;
        let mut rec = self.records().into_iter().find(|r| r.id == id).ok_or_else(|| AppError::NotFound("That request isn't on this device any more.".into()))?;
        let Some(album_id) = rec.lidarr_album_id.filter(|_| rec.blocked.as_deref() == Some(download_id)) else {
            return Err(AppError::Invalid(MOVED_ON.into()));
        };
        if !self.status().ready {
            return Err(AppError::Invalid("Lidarr's setup check hasn't passed, so Platter won't ask it for anything. Run the check in Settings.".into()));
        }
        let (client, route) = self.follow_route().await?;
        let whole = route.whole_asks();
        if !whole && matches!(LidarrGet::route(route.as_ref()), Route::Bridge | Route::Computer) {
            return Err(AppError::Invalid(OLD_HOME.into()));
        }
        let s = client.standing(album_id, &rec.release_group_id).await?;
        let album = s.album.ok_or_else(|| AppError::NotFound("The album isn't in Lidarr any more. Get it again.".into()))?;
        if map_status(&album, &s.queue, &s.history) == RequestState::Imported {
            return Err(AppError::Invalid("It's on your server now.".into()));
        }
        if !s.queue_read {
            return Err(AppError::Network("Lidarr's queue couldn't be read. Try again in a moment.".into()));
        }
        let ask = AnotherAsk { album_id, download_id: download_id.to_string(), since: failed::sent_at(&rec), title: rec.title.clone(), artist: rec.artist.clone() };
        // One that isn't in the queue any more needs no deleting.
        if let Some(q) = s.queue.iter().find(|q| q.download_id.as_deref() == Some(download_id)) {
            if !(q.import_blocked() || q.import_failed()) || !failed::ours(&rec, q, &s.history) {
                return Err(AppError::Invalid(MOVED_ON.into()));
            }
            if self.practice_active() {
                self.log_practice(&what(&ask).replacen("Deleted", "Would delete", 1), &copy(q), "Another copy looked for")?;
                return Err(AppError::Invalid(PRACTICE.into()));
            }
            // Written down first: should the answer get lost, the next look
            // knows why the download went ([`went_as_asked`]).
            rec.dropping = Some(download_id.to_string());
            self.upsert(&rec)?;
            let asked = if whole {
                let old = || AppError::Invalid(OLD_HOME.into());
                match route.ask(&HomeAsk::Another(ask)).await {
                    None => Err(old()),
                    Some(Err(e)) if e.message().contains(TOO_OLD) => Err(old()),
                    Some(r) => r.and_then(read::<Dropped>),
                }
            } else {
                self.drop_copy(&client, &self.writer_for(route), &ask).await
            };
            if let Err(e) = asked {
                if refused(&e) {
                    rec.dropping = None;
                    self.upsert(&rec)?;
                }
                return Err(e);
            }
        }
        // Kept before anything else goes out: from here on it's a request
        // that waits to be sent, whatever happens to this try.
        let now = (self.inner.clock)();
        rec.dropped.push(download_id.to_string());
        rec.dropping = None;
        rec.blocked = None;
        rec.stuck_since = None;
        rec.progress = None;
        rec.state = RequestState::Queued;
        rec.message = Some(SEARCH_PENDING.into());
        rec.attempts = 0;
        rec.wait_until = None;
        rec.searched_at = Some(now);
        rec.updated_at = now;
        self.upsert(&rec)?;
        let speed = if rec.quick { Speed::Quick } else { Speed::Usual };
        let next = match self.send_to(rec.clone(), &Dest::Library, speed).await {
            Ok(r) => r,
            Err(e) => self.after_send_error(rec, &e),
        };
        self.upsert(&next)?;
        Ok(next)
    }

    /// The home side's end of [`Self::another_copy`].
    pub(super) async fn drop_for_device(&self, a: &AnotherAsk) -> AppResult<Dropped> {
        if a.download_id.trim().is_empty() || a.download_id.len() > 200 || a.title.len() > 500 || a.artist.len() > 500 {
            return Err(AppError::Invalid("That request wasn't readable.".into()));
        }
        let _one = self.lock.lock().await;
        let (client, route) = self.follow_route().await?;
        self.drop_copy(&client, &self.writer_for(route), a).await
    }
}

/// A delete the user asked for whose answer never came: once the download
/// has left the queue and Lidarr didn't add it after all, it went as asked.
/// True when `r` now looks for another copy.
pub fn went_as_asked(r: &mut RequestRecord, queue: &[QueueItem], history: &[HistoryItem], now: i64) -> bool {
    let Some(d) = r.dropping.clone() else { return false };
    if queue.iter().any(|q| q.download_id.as_deref() == Some(d.as_str())) {
        return false;
    }
    r.dropping = None;
    r.blocked = None;
    let added = |h: &HistoryItem| ["downloadImported", "trackFileImported"].contains(&h.event_type.as_str());
    if history.iter().any(|h| h.download_id.as_deref() == Some(d.as_str()) && added(h)) {
        return false;
    }
    r.dropped.push(d);
    r.stuck_since = None;
    r.progress = None;
    r.searched_at = Some(now);
    r.searches = 1;
    r.next_search_at = Some(now);
    true
}

/// The message on a request that has the button.
pub fn note(q: &QueueItem) -> String {
    format!("It's downloaded, but Lidarr isn't sure about this copy{}. Add it on Lidarr's Activity page, or get another, which deletes this one.", recover::because(q.why().as_deref()))
}
