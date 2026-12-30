//! ListenBrainz top recordings for an artist (by MusicBrainz id): the global
//! Popular list. No key is needed for answers ListenBrainz has cached; for
//! the rest it asks for a user token (free, from the user's ListenBrainz
//! settings), sent as `Authorization: Token <token>` when one is saved.

use std::borrow::Cow;

use serde::Deserialize;
use serde_json::Value;

use super::http::InfoHttp;
use super::limit::Limiter;
use super::{Fetch, FetchError, is_mbid};
use crate::db::popular::GlobalTop;

pub const API: &str = "https://api.listenbrainz.org/1/";

pub struct ListenBrainz<'a> {
    pub http: &'a dyn InfoHttp,
    pub limiter: &'a Limiter,
    pub token: Option<&'a str>,
}

/// What one lookup gives.
#[derive(Debug, Clone, PartialEq)]
pub struct TopRecordings {
    pub top: GlobalTop,
    /// Artist credit names on the recordings (for names with separators).
    pub credit_names: Vec<String>,
}

/// One recording in a top-recordings reply. Only these fields are read; the
/// rest of the answer (often several MB) is skipped while parsing.
#[derive(Deserialize)]
struct Rec<'a> {
    #[serde(borrow, default)]
    recording_name: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    release_name: Option<Cow<'a, str>>,
    #[serde(default)]
    total_listen_count: Option<u64>,
    #[serde(borrow, default)]
    artists: Option<Vec<Credit<'a>>>,
}

#[derive(Deserialize)]
struct Credit<'a> {
    #[serde(borrow, default)]
    artist_credit_name: Option<Cow<'a, str>>,
}

/// Parse a top-recordings reply: a JSON array of recordings, kept as the
/// top songs with the releases they came out on. Anything else is a bad
/// answer.
pub fn parse(body: &[u8]) -> Result<Option<TopRecordings>, FetchError> {
    let items: Vec<Rec> = serde_json::from_slice(body)
        .map_err(|e| FetchError::Unavailable(format!("ListenBrainz answer is not a list of recordings: {e}")))?;
    let mut entries = Vec::with_capacity(items.len());
    let mut credit_names: Vec<String> = Vec::new();
    for it in items {
        let Some(title) = it.recording_name.as_deref().map(str::trim).filter(|t| !t.is_empty()) else {
            continue;
        };
        let release = it.release_name.as_deref().map(str::trim).filter(|r| !r.is_empty()).map(str::to_owned);
        entries.push((title.to_owned(), it.total_listen_count.unwrap_or(0), release));
        for a in it.artists.iter().flatten() {
            if let Some(n) = a.artist_credit_name.as_deref().map(str::trim)
                && !n.is_empty()
                && !credit_names.iter().any(|c| c == n)
            {
                credit_names.push(n.to_owned());
            }
        }
    }
    if entries.is_empty() {
        return Ok(None);
    }
    Ok(Some(TopRecordings { top: GlobalTop::from_entries("listenbrainz", entries), credit_names }))
}

/// One of an artist's best known songs, for music the library doesn't have.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnownSong {
    pub recording: String,
    pub title: String,
    pub album: Option<String>,
    pub duration_ms: Option<u64>,
    /// The release whose front cover the Cover Art Archive has.
    pub cover_release: Option<String>,
}

#[derive(Deserialize)]
struct SongRec<'a> {
    #[serde(borrow, default)]
    recording_mbid: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    recording_name: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    release_name: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    caa_release_mbid: Option<Cow<'a, str>>,
    #[serde(default)]
    length: Option<f64>,
    #[serde(default)]
    total_listen_count: Option<u64>,
}

/// Songs kept per artist.
const KNOWN_SONGS: usize = 20;

/// The same reply as [`parse`] reads, as plain songs: most listened first,
/// each song once, without live takes, remixes and other versions.
pub fn parse_songs(body: &[u8]) -> Result<Vec<KnownSong>, FetchError> {
    let mut items: Vec<SongRec> = serde_json::from_slice(body)
        .map_err(|e| FetchError::Unavailable(format!("ListenBrainz answer is not a list of recordings: {e}")))?;
    items.sort_by_key(|r| std::cmp::Reverse(r.total_listen_count.unwrap_or(0)));
    let mut seen = std::collections::HashSet::new();
    let text = |s: &Option<Cow<str>>| s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let mut out = Vec::new();
    for r in &items {
        let Some(title) = text(&r.recording_name) else { continue };
        let fold = crate::identity::fold::fold_title(&title);
        if !fold.version.is_empty() || fold.title.is_empty() || !seen.insert(fold.title) {
            continue;
        }
        out.push(KnownSong {
            recording: text(&r.recording_mbid).unwrap_or_default(),
            title,
            album: text(&r.release_name),
            duration_ms: r.length.filter(|l| *l > 0.0).map(|l| l as u64),
            cover_release: text(&r.caa_release_mbid).filter(|m| is_mbid(m)),
        });
        if out.len() >= KNOWN_SONGS {
            break;
        }
    }
    Ok(out)
}

/// An artist's listener numbers on ListenBrainz (all time). Only the totals
/// are kept; the reply's list of top listeners is never read.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LbStats {
    pub mbid: String,
    /// People who listened.
    pub listeners: Option<u64>,
    /// Listens in all.
    pub listens: Option<u64>,
}

#[derive(Deserialize)]
struct StatsReply {
    payload: StatsPayload,
}

#[derive(Deserialize)]
struct StatsPayload {
    #[serde(default)]
    total_user_count: Option<u64>,
    #[serde(default)]
    total_listen_count: Option<u64>,
}

/// Parse a listeners reply (`stats/artist/<mbid>/listeners`).
pub fn parse_stats(body: &[u8], mbid: &str) -> Result<Option<LbStats>, FetchError> {
    let r: StatsReply = serde_json::from_slice(body)
        .map_err(|e| FetchError::Unavailable(format!("ListenBrainz stats answer is unexpected: {e}")))?;
    let (listeners, listens) = (r.payload.total_user_count, r.payload.total_listen_count);
    if listeners.is_none() && listens.is_none() {
        return Ok(None);
    }
    Ok(Some(LbStats { mbid: mbid.to_owned(), listeners, listens }))
}

impl ListenBrainz<'_> {
    /// The artist's listener and listen totals. `Ok(None)` when ListenBrainz
    /// has no stats for them yet.
    pub async fn artist_stats(&self, mbid: &str) -> Fetch<LbStats> {
        if !is_mbid(mbid) {
            return Ok(None);
        }
        let url = format!("{API}stats/artist/{mbid}/listeners");
        let resp = self.limiter.get(self.http, &url, &self.headers()).await?;
        match resp.status {
            200 => parse_stats(&resp.body, mbid),
            401 | 403 if self.token.is_some() => Err(FetchError::KeyRejected),
            204 | 400 | 401 | 403 | 404 => Ok(None),
            s => Err(FetchError::Unavailable(format!("ListenBrainz answered {s}"))),
        }
    }

    fn headers(&self) -> Vec<(&'static str, String)> {
        self.token.map(|t| vec![("Authorization", format!("Token {t}"))]).unwrap_or_default()
    }

    /// The artist's best known songs ([`parse_songs`]). `Ok(None)` as for
    /// [`Self::top`].
    pub async fn songs(&self, mbid: &str) -> Fetch<Vec<KnownSong>> {
        let Some(body) = self.recordings(mbid).await? else { return Ok(None) };
        parse_songs(&body).map(|s| Some(s).filter(|s| !s.is_empty()))
    }

    /// The artist's top recordings. `Ok(None)` when ListenBrainz has none, or
    /// wants a token and none is saved.
    pub async fn top(&self, mbid: &str) -> Fetch<TopRecordings> {
        match self.recordings(mbid).await? {
            Some(body) => parse(&body),
            None => Ok(None),
        }
    }

    async fn recordings(&self, mbid: &str) -> Fetch<Vec<u8>> {
        if !is_mbid(mbid) {
            return Ok(None);
        }
        let url = format!("{API}popularity/top-recordings-for-artist/{mbid}");
        let resp = self.limiter.get(self.http, &url, &self.headers()).await?;
        match resp.status {
            200 => Ok(Some(resp.body.to_vec())),
            401 | 403 if self.token.is_some() => Err(FetchError::KeyRejected),
            // No token: ListenBrainz only answers what it has cached.
            401 | 403 => Ok(None),
            400 | 404 => Ok(None),
            s => Err(FetchError::Unavailable(format!("ListenBrainz answered {s}"))),
        }
    }

    /// Check a token: `Err(KeyRejected)` when ListenBrainz says it's invalid.
    pub async fn validate(&self) -> Result<(), FetchError> {
        let resp = self.limiter.get(self.http, &format!("{API}validate-token"), &self.headers()).await?;
        if !resp.ok() {
            return Err(FetchError::Unavailable(format!("ListenBrainz answered {}", resp.status)));
        }
        let v: Value = resp.json().map_err(FetchError::from)?;
        match v.get("valid").and_then(Value::as_bool) {
            Some(true) => Ok(()),
            Some(false) => Err(FetchError::KeyRejected),
            None => Err(FetchError::Unavailable("ListenBrainz token check: bad answer".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::http::fake::FakeHttp;
    use super::*;

    const MBID: &str = "11111111-2222-3333-4444-555555555555";

    fn rec(title: &str, n: u64, credit: &str) -> Value {
        serde_json::json!({
            "artist_mbids": [MBID], "artist_name": credit,
            "artists": [{"artist_credit_name": credit, "artist_mbid": MBID, "join_phrase": ""}],
            "recording_mbid": "r", "recording_name": title, "release_name": "LP",
            "total_listen_count": n, "total_user_count": 1, "length": 200000
        })
    }

    fn lb<'a>(http: &'a FakeHttp, limiter: &'a Limiter, token: Option<&'a str>) -> ListenBrainz<'a> {
        ListenBrainz { http, limiter, token }
    }

    #[tokio::test]
    async fn parses_and_merges_recordings() {
        let http = FakeHttp::new();
        let body = serde_json::json!([
            rec("Big Song", 900, "Rue, The Moth"),
            rec("Other", 500, "Rue, The Moth"),
            rec("Big Song - 2011 Remaster", 200, "Rue, The Moth"),
        ]);
        http.route("top-recordings-for-artist", 200, &body.to_string());
        let l = Limiter::per_second(100.0);
        let got = lb(&http, &l, None).top(MBID).await.unwrap().unwrap();
        assert_eq!(got.top.from, "listenbrainz");
        let titles: Vec<_> = got.top.songs.iter().map(|s| (s.title.as_str(), s.listens)).collect();
        assert_eq!(titles, [("Big Song", 1100), ("Other", 500)]);
        // The release each recording came out on is kept (once) to pick the library copy.
        assert_eq!(got.top.songs[0].releases, ["LP"]);
        assert_eq!(got.credit_names, ["Rue, The Moth"]);
        assert!(http.urls()[0].ends_with(&format!("top-recordings-for-artist/{MBID}")));
    }

    #[tokio::test]
    async fn known_songs_are_the_plain_ones_with_their_covers() {
        let http = FakeHttp::new();
        let mut hit = rec("Big Song", 900, "Rue");
        hit["caa_release_mbid"] = MBID.into();
        let body = serde_json::json!([rec("Other", 500, "Rue"), rec("Big Song (Live)", 950, "Rue"), hit, rec("big song", 100, "Rue"), {"recording_name": null}]);
        http.route("top-recordings-for-artist", 200, &body.to_string());
        let l = Limiter::per_second(100.0);
        let got = lb(&http, &l, None).songs(MBID).await.unwrap().unwrap();
        assert_eq!(got.iter().map(|s| s.title.as_str()).collect::<Vec<_>>(), ["Big Song", "Other"]);
        assert_eq!((got[0].cover_release.as_deref(), got[0].duration_ms, got[0].album.as_deref()), (Some(MBID), Some(200_000), Some("LP")));
        assert_eq!(got[1].cover_release, None);
        http.route("top-recordings-for-artist", 200, "[]");
        assert_eq!(lb(&http, &l, None).songs(MBID).await, Ok(None));
    }

    #[tokio::test]
    async fn token_goes_in_the_header_only() {
        let http = FakeHttp::new();
        http.route("top-recordings-for-artist", 200, "[]");
        let l = Limiter::per_second(100.0);
        assert_eq!(lb(&http, &l, Some("tok")).top(MBID).await, Ok(None));
        let log = http.log.lock();
        assert_eq!(log[0].1, vec![("Authorization", "Token tok".to_string())]);
        assert!(!log[0].0.contains("tok"));
    }

    #[tokio::test]
    async fn statuses() {
        let l = Limiter::per_second(100.0);
        let http = FakeHttp::new();
        http.route("top-recordings-for-artist", 401, r#"{"code":401,"error":"token"}"#);
        assert_eq!(lb(&http, &l, None).top(MBID).await, Ok(None), "no token: nothing");
        assert_eq!(lb(&http, &l, Some("bad")).top(MBID).await, Err(FetchError::KeyRejected));
        http.route("top-recordings-for-artist", 404, "{}");
        assert_eq!(lb(&http, &l, None).top(MBID).await, Ok(None));
        http.route("top-recordings-for-artist", 200, r#"{"unexpected": true}"#);
        assert!(matches!(lb(&http, &l, None).top(MBID).await, Err(FetchError::Unavailable(_))));
        http.route("top-recordings-for-artist", 200, "not json");
        assert!(matches!(lb(&http, &l, None).top(MBID).await, Err(FetchError::Unavailable(_))));
        http.fail("top-recordings-for-artist");
        assert!(matches!(lb(&http, &l, None).top(MBID).await, Err(FetchError::Unavailable(_))));
        // Not an MBID: no request at all.
        let before = http.calls("api.listenbrainz.org");
        assert_eq!(lb(&http, &l, None).top("nope").await, Ok(None));
        assert_eq!(http.calls("api.listenbrainz.org"), before);
    }

    #[tokio::test]
    async fn validates_tokens() {
        let l = Limiter::per_second(100.0);
        let http = FakeHttp::new();
        http.route("validate-token", 200, r#"{"code":200,"message":"Token valid.","valid":true}"#);
        assert_eq!(lb(&http, &l, Some("t")).validate().await, Ok(()));
        http.route("validate-token", 200, r#"{"code":200,"message":"Token invalid.","valid":false}"#);
        assert_eq!(lb(&http, &l, Some("t")).validate().await, Err(FetchError::KeyRejected));
    }
}
