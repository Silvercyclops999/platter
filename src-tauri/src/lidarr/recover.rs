//! What a request does when its download goes wrong, so it comes right by
//! itself or says plainly what's the matter.
//!
//! - A copy that came down broken (damaged, incomplete, wrong password):
//!   Lidarr drops it and usually looks for another at once. The request
//!   keeps looking with it, and asks itself when Lidarr doesn't. After
//!   [`MAX_BAD`] broken copies in a row it stops and says so.
//! - A finished download Lidarr can't add yet, or one that left the queue
//!   without a word: waited on for a while, then said.
//!
//! Nothing here writes to Lidarr. Clearing a download Lidarr can't import
//! is `failed`.

use super::api::{HistoryItem, QueueItem};
use super::request::RequestRecord;
use crate::jellyfin::types::unix_s;

/// Most broken copies in a row before a request stops.
pub const MAX_BAD: usize = 3;
/// How long Lidarr gets to look for another copy itself before Platter asks.
pub const LIDARR_FIRST_S: i64 = 90;
/// A finished download Lidarr says it can't add is said to be stuck after this.
pub const STUCK_AFTER_S: i64 = 10 * 60;
/// The same when Lidarr gives no reason.
pub const SLOW_IMPORT_S: i64 = 30 * 60;
/// Lidarr waiting for someone to import a download by hand stays that way
/// this long before Platter says so. It's never cleared without a tap.
pub const BLOCKED_AFTER_S: i64 = 2 * 60;
/// A grabbed download that isn't in Lidarr's queue is given up on after this.
pub const GONE_AFTER_S: i64 = 15 * 60;
/// How far apart the device's and Lidarr's clocks may be.
pub const CLOCK_SLACK_S: i64 = 60;

pub const GONE_NOTE: &str = "The download went away before Lidarr had the album. Get it again to try another copy.";
pub const REMOVED_NOTE: &str = "The download was taken out of Lidarr. Get it again to try another copy.";
pub const PAUSED_NOTE: &str = "Your download client is paused. This comes in once it runs again.";
pub const CLIENT_AWAY_NOTE: &str = "Lidarr can't reach your download client right now. This carries on once it can.";

impl RequestRecord {
    /// Whether a download of this request's is over: cleared, deleted because
    /// the user asked, or broken.
    pub fn over(&self, download: &str) -> bool {
        [&self.cleared, &self.dropped, &self.bad].iter().any(|l| l.iter().any(|d| d == download))
    }
}

/// What an event is remembered by when Lidarr names no download.
fn event_key(h: &HistoryItem) -> String {
    match h.download_id.as_deref().filter(|d| !d.trim().is_empty()) {
        Some(d) => d.to_string(),
        None => format!("history-{}", h.id),
    }
}

/// The history that says how `r` stands: nothing about downloads that are
/// over (cleared, or broken), and nothing from before the request went out
/// (an old failure doesn't fail a new try). An album Lidarr already had
/// keeps its whole history.
pub fn history_that_counts(r: &RequestRecord, history: Vec<HistoryItem>) -> Vec<HistoryItem> {
    let since = r.searched_at.unwrap_or(r.created_at).max(r.created_at) - CLOCK_SLACK_S;
    history
        .into_iter()
        .filter(|h| {
            let key = event_key(h);
            let over = r.over(&key);
            let old = !r.already_in_lidarr && unix_s(&h.date).is_some_and(|t| t < since);
            !over && !old
        })
        .collect()
}

/// Lidarr's queue without the downloads that are over: Lidarr can list one
/// a little longer, or again with a failed state.
pub fn queue_that_counts(r: &RequestRecord, queue: &[QueueItem]) -> Vec<QueueItem> {
    queue.iter().filter(|q| !q.download_id.as_ref().is_some_and(|d| r.over(d))).cloned().collect()
}

/// The download that came down broken, when that's where the album stands:
/// what to remember it by, and why. The queue and history are the ones that
/// count.
pub fn broken(album_id: i64, queue: &[QueueItem], history: &[HistoryItem]) -> Option<(String, Option<String>)> {
    if let Some(q) = queue.iter().find(|q| q.album_id == Some(album_id)) {
        let id = q.download_id.clone().filter(|d| !d.trim().is_empty())?;
        return q.download_failed().then(|| (id, q.why()));
    }
    let h = latest(album_id, history)?;
    (h.event_type == "downloadFailed").then(|| (event_key(h), h.message()))
}

/// The newest event that says where the album stands.
pub fn latest(album_id: i64, history: &[HistoryItem]) -> Option<&HistoryItem> {
    const TELLING: [&str; 7] = ["grabbed", "downloadFailed", "downloadImported", "trackFileImported", "albumImportIncomplete", "importFailed", "downloadIgnored"];
    history.iter().find(|h| h.album_id.is_none_or(|a| a == album_id) && TELLING.contains(&h.event_type.as_str()))
}

/// A reason as it goes in the middle of a sentence: no links, no trailing
/// dots, and short.
pub fn plain(why: &str) -> String {
    let w = why.split("http").next().unwrap_or_default().trim().trim_end_matches(['-', '.', ':', ' ', '(']).trim();
    if w.chars().count() > 120 { format!("{}...", w.chars().take(117).collect::<String>().trim_end()) } else { w.to_string() }
}

pub(super) fn because(why: Option<&str>) -> String {
    why.map(plain).filter(|w| !w.is_empty()).map(|w| format!(" ({w})")).unwrap_or_default()
}

/// The request's message once a copy came down broken.
pub fn broken_note(why: Option<&str>) -> String {
    format!("That copy was broken{}. Getting another.", because(why))
}

/// The message once [`MAX_BAD`] copies did.
pub fn gave_up_note(why: Option<&str>) -> String {
    format!("{MAX_BAD} copies in a row came down broken{}. Get it again to try once more.", because(why))
}

/// A finished download Lidarr hasn't added for a while.
pub fn stuck_note(q: &QueueItem) -> String {
    if q.import_blocked() {
        return format!("It's downloaded, but Lidarr wants someone to add it by hand{}. Lidarr's Activity page has it.", because(q.why().as_deref()));
    }
    match q.why().as_deref().map(plain).filter(|w| !w.is_empty()) {
        Some(w) => format!("It's downloaded, but Lidarr can't add it yet ({w}). Lidarr keeps trying, and its Activity page has it."),
        None => "It's downloaded, but Lidarr hasn't added it yet. Lidarr's Activity page has it.".into(),
    }
}

/// What to say about a download that isn't moving for a reason the
/// download client gives.
pub fn client_note(q: &QueueItem) -> Option<&'static str> {
    if q.status.eq_ignore_ascii_case("paused") {
        Some(PAUSED_NOTE)
    } else if q.status.eq_ignore_ascii_case("downloadClientUnavailable") {
        Some(CLIENT_AWAY_NOTE)
    } else {
        None
    }
}

/// Note one more broken copy on `r`. True when another is looked for,
/// false once there were too many.
pub fn note_broken(r: &mut RequestRecord, id: String, now: i64) -> bool {
    r.bad.push(id);
    r.progress = None;
    r.stuck_since = None;
    if r.bad.len() >= MAX_BAD {
        return false;
    }
    // Lidarr looks for another itself first; the usual search again (with
    // every check) goes out when that brought nothing.
    r.searched_at = Some(now);
    r.searches = 1;
    r.next_search_at = Some(now + LIDARR_FIRST_S);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasons_read_plainly() {
        assert_eq!(plain("Aborted, cannot be completed - https://example.org/not-complete"), "Aborted, cannot be completed");
        assert_eq!(plain("Unpacking failed."), "Unpacking failed");
        assert_eq!(plain("  "), "");
        assert!(plain(&"x".repeat(400)).chars().count() <= 120);
        assert_eq!(broken_note(None), "That copy was broken. Getting another.");
        assert_eq!(broken_note(Some("Repair failed, not enough repair blocks")), "That copy was broken (Repair failed, not enough repair blocks). Getting another.");
    }
}
