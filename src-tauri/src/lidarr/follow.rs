//! How often each request is looked at while Lidarr works on it.
//!
//! Straight to Lidarr a look costs nothing, so anything on its way is looked
//! at every round. Away from home every look is messages through a relay that
//! carries a few hundred a day for the whole house, so only what moves now
//! is followed closely, and an album that isn't out yet hardly at all.

use super::Lidarr;
use super::request::{RETRY_EVERY, RequestRecord, followed};
use super::status::RequestState;
use crate::error::AppResult;

const MINUTE: i64 = 60;
const HOUR: i64 = 60 * MINUTE;
/// Away from home, how long a setup check that didn't pass waits before a
/// search again tries it once more (the check is a lot of messages).
pub const HELD_FAR_S: i64 = HOUR;

/// How long to leave a request between two looks, in seconds. 0: every round.
fn look_every(r: &RequestRecord, now: i64, far: bool) -> i64 {
    if r.next_search_at.is_some_and(|t| t <= now) {
        return 0;
    }
    let waiting = r.state == RequestState::NotFound || r.comes_out.is_some();
    if !far {
        return if waiting { RETRY_EVERY.as_secs() as i64 } else { 0 };
    }
    let quiet = now - r.updated_at.max(r.asked_at.unwrap_or(0));
    // Lidarr grabs within minutes of a search; a download takes longer.
    let lively = if r.state == RequestState::Searching { 10 * MINUTE } else { HOUR };
    match quiet {
        _ if waiting => 6 * HOUR,
        q if q < lively => 0,
        q if q < 6 * HOUR => 15 * MINUTE,
        _ => 2 * HOUR,
    }
}

impl Lidarr {
    /// Look at the requests whose turn it is.
    pub(super) async fn follow_due(&self) -> AppResult<()> {
        let (now, far) = ((self.inner.clock)(), self.far());
        let looked = self.looked.lock().clone();
        let due = |r: &RequestRecord| followed(r) && looked.get(&r.id).is_none_or(|t| now - t >= look_every(r, now, far));
        if self.records().iter().any(due) {
            self.refresh_those(due).await?;
        }
        Ok(())
    }

    /// Note a look at these requests; ones off the list are forgotten.
    pub(super) fn looked_at(&self, ids: impl Iterator<Item = String>, list: &[RequestRecord]) {
        let now = (self.inner.clock)();
        let mut l = self.looked.lock();
        l.retain(|id, _| list.iter().any(|r| r.id == *id));
        l.extend(ids.map(|id| (id, now)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(state: &str) -> RequestRecord {
        serde_json::from_value(serde_json::json!({
            "id": "1", "releaseGroupId": "x", "title": "t", "artist": "a", "state": state, "createdAt": 0, "updatedAt": 0
        }))
        .unwrap()
    }

    #[test]
    fn away_from_home_only_what_moves_is_followed_closely() {
        let r = rec("searching");
        assert_eq!(look_every(&r, 5 * MINUTE, true), 0);
        assert_eq!(look_every(&r, HOUR, true), 15 * MINUTE);
        assert_eq!(look_every(&r, 10 * HOUR, true), 2 * HOUR);
        assert_eq!(look_every(&rec("downloading"), 30 * MINUTE, true), 0);
        let out = RequestRecord { comes_out: Some(90 * 24 * HOUR), next_search_at: Some(90 * 24 * HOUR), ..rec("searching") };
        assert_eq!(look_every(&out, MINUTE, true), 6 * HOUR);
        assert_eq!(look_every(&out, MINUTE, false), RETRY_EVERY.as_secs() as i64);
        assert_eq!(look_every(&out, 90 * 24 * HOUR, true), 0, "its day");
        assert_eq!(look_every(&r, 10 * HOUR, false), 0, "at home every look is free");
    }
}
