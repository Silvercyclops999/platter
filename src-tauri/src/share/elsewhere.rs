//! Music links from other apps: a song, album or artist link a friend sent,
//! pasted into Search. Only the link leaves the computer, to find out what
//! it points at; Search then looks for that in the library (and offers Get
//! when it isn't there).
//!
//! Store links with a number in them are read from the store's own public
//! lookup (iTunes, Deezer). Everything else goes to the song.link API,
//! which reads links from most streaming services.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::artistinfo::http::InfoHttp;
use crate::error::{AppError, AppResult};

pub const ODESLI_API: &str = "https://api.song.link/v1-alpha.1/links";
pub const ITUNES_LOOKUP: &str = "https://itunes.apple.com/lookup";
pub const DEEZER_API: &str = "https://api.deezer.com";
/// The page details (oEmbed) of the service whose artist links song.link
/// can't read: the title is the artist's name.
pub const ARTIST_PAGE_DETAILS: &str = "https://open.spotify.com/oembed";
/// Longest link read.
pub const MAX_LINK: usize = 600;

/// The hosts whose links are read (the big streaming services, their short
/// links, and song.link's own pages).
const HOSTS: &[&str] = &[
    "open.spotify.com",
    "play.spotify.com",
    "spotify.link",
    "music.apple.com",
    "geo.music.apple.com",
    "itunes.apple.com",
    "music.youtube.com",
    "youtube.com",
    "m.youtube.com",
    "youtu.be",
    "tidal.com",
    "listen.tidal.com",
    "deezer.com",
    "deezer.page.link",
    "link.deezer.com",
    "soundcloud.com",
    "on.soundcloud.com",
    "music.amazon.com",
    "music.amazon.co.uk",
    "music.amazon.de",
    "music.amazon.ca",
    "song.link",
    "album.link",
    "artist.link",
    "odesli.co",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LinkKind {
    Song,
    Album,
    Artist,
}

/// What a link points at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkFind {
    pub kind: LinkKind,
    /// The song's or album's title, or the artist's name.
    pub title: String,
    /// Empty for an artist link, or when the service didn't say.
    pub artist: String,
    /// What Search looks for: the artist and the title.
    pub query: String,
}

impl LinkFind {
    fn new(kind: LinkKind, title: &str, artist: &str) -> Option<Self> {
        let title = title.trim();
        let artist = artist.trim();
        if title.is_empty() {
            return None;
        }
        let query = if artist.is_empty() || kind == LinkKind::Artist {
            title.to_string()
        } else {
            format!("{} {}", lead_artist(artist), plain_title(title))
        };
        Some(Self { kind, title: title.to_string(), artist: artist.to_string(), query })
    }
}

/// The first name in a credit ("A, B & C feat. D" is A): the library may
/// credit the others differently, and Search wants every word to match.
fn lead_artist(credit: &str) -> &str {
    // ASCII lowering keeps every byte where it was, so the cut lands in the credit too.
    let lower = credit.to_ascii_lowercase();
    let cut = [", ", " & ", " feat", " ft.", " x ", " with ", " and "]
        .iter()
        .filter_map(|sep| lower.find(sep))
        .filter(|i| *i > 0)
        .min()
        .unwrap_or(credit.len());
    credit[..cut].trim()
}

/// A title without featured artists or edition notes, which libraries tag
/// in many ways: "Song (feat. X) - Remastered 2011" is "Song".
fn plain_title(title: &str) -> String {
    const NOTES: &[&str] = &["feat", "ft.", "with ", "remaster", "deluxe", "edition", "bonus", "explicit", "clean"];
    // A video's own notes ("Official Music Video", "Lyric Video"), only when
    // that is all the brackets say: "Official Remix" is another recording.
    const VIDEO_WORDS: &[&str] = &["official", "music", "video", "audio", "lyric", "lyrics", "visualizer", "visualiser", "hd", "hq", "4k", "mv"];
    // A version is another recording ("Mara's Version", "Live Version")
    // unless it only says which release it's from.
    const SAME_VERSIONS: &[&str] = &["album version", "single version", "original version", "lp version"];
    let is_note = |part: &str| {
        let p = part.trim().to_lowercase();
        NOTES.iter().any(|n| p.starts_with(n) || (n.len() > 4 && p.contains(n)))
            || SAME_VERSIONS.contains(&p.as_str())
            || p.split_whitespace().all(|w| VIDEO_WORDS.contains(&w))
    };
    let mut out = String::new();
    let mut rest = title;
    while let Some(open) = rest.find(['(', '[']) {
        let close = if rest[open..].starts_with('(') { ')' } else { ']' };
        let Some(len) = rest[open..].find(close) else { break };
        let inner = &rest[open + 1..open + len];
        out.push_str(&rest[..open]);
        if !is_note(inner) {
            out.push_str(&rest[open..=open + len]);
        }
        rest = &rest[open + len + 1..];
    }
    out.push_str(rest);
    if let Some(i) = out.find(" - ")
        && is_note(&out[i + 3..])
    {
        out.truncate(i);
    }
    let plain = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if plain.is_empty() { title.trim().to_string() } else { plain }
}

/// A link, read for what lookup it needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recognised {
    /// An iTunes store id (song, album or artist), with the store's
    /// country when the link names one.
    Itunes { id: String, kind: LinkKind, country: Option<String> },
    Deezer { id: String, kind: LinkKind },
    /// An artist link read from the service's page details.
    ArtistPage { url: String },
    /// Anything song.link reads.
    Odesli { url: String },
}

/// Whether `text` is a music link Search can look up.
pub fn is_music_link(text: &str) -> bool {
    recognise(text).is_some()
}

/// Read a pasted link. `None` for text that isn't one of the known hosts'
/// links.
pub fn recognise(text: &str) -> Option<Recognised> {
    let text = text.trim();
    if text.len() > MAX_LINK || text.contains(char::is_whitespace) {
        return None;
    }
    let with_scheme = if text.starts_with("http://") || text.starts_with("https://") { text.to_string() } else { format!("https://{text}") };
    let url = url::Url::parse(&with_scheme).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if !HOSTS.contains(&host) {
        return None;
    }
    let parts: Vec<&str> = url.path_segments().map(|s| s.filter(|p| !p.is_empty()).collect()).unwrap_or_default();
    // A bare home page isn't a link to anything.
    if parts.is_empty() && url.query().is_none() {
        return None;
    }
    let mut clean = url.clone();
    clean.set_fragment(None);
    if host.ends_with("apple.com")
        && let Some(r) = apple(&url, &parts)
    {
        return Some(r);
    }
    if host == "deezer.com"
        && let Some(r) = deezer(&parts)
    {
        return Some(r);
    }
    if host == "open.spotify.com" && parts.contains(&"artist") {
        return Some(Recognised::ArtistPage { url: clean.into() });
    }
    Some(Recognised::Odesli { url: clean.into() })
}

/// music.apple.com/us/album/name/123?i=456 (a song), /album/name/123,
/// /song/name/456, /artist/name/789.
fn apple(url: &url::Url, parts: &[&str]) -> Option<Recognised> {
    let numeric = |s: &str| {
        let s = s.strip_prefix("id").unwrap_or(s);
        (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.to_string())
    };
    // music.apple.com/us/...: the first part is the store's country.
    let country = parts.first().filter(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_alphabetic())).map(|p| p.to_ascii_lowercase());
    if let Some(i) = url.query_pairs().find(|(k, _)| k == "i").and_then(|(_, v)| numeric(&v)) {
        return Some(Recognised::Itunes { id: i, kind: LinkKind::Song, country });
    }
    let at = parts.iter().position(|p| matches!(*p, "album" | "song" | "artist"))?;
    let kind = match parts[at] {
        "album" => LinkKind::Album,
        "song" => LinkKind::Song,
        _ => LinkKind::Artist,
    };
    let id = parts[at + 1..].iter().rev().find_map(|p| numeric(p))?;
    Some(Recognised::Itunes { id, kind, country })
}

/// deezer.com/en/track/123, /album/123, /artist/123.
fn deezer(parts: &[&str]) -> Option<Recognised> {
    let at = parts.iter().position(|p| matches!(*p, "track" | "album" | "artist"))?;
    let id = parts.get(at + 1).filter(|s| s.bytes().all(|b| b.is_ascii_digit()))?;
    let kind = match parts[at] {
        "track" => LinkKind::Song,
        "album" => LinkKind::Album,
        _ => LinkKind::Artist,
    };
    Some(Recognised::Deezer { id: id.to_string(), kind })
}

async fn get_json(http: &dyn InfoHttp, url: &str) -> AppResult<Value> {
    let r = http.get(url, &[("Accept", "application/json".to_string())]).await?;
    if r.status == 404 || r.status == 400 {
        return Err(AppError::NotFound("that link".into()));
    }
    if !r.ok() {
        return Err(AppError::Network(format!("link lookup answered {}", r.status)));
    }
    r.json()
}

fn str_at<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// What `text` points at. NotFound when the service doesn't know the link.
pub async fn find(http: &dyn InfoHttp, text: &str) -> AppResult<LinkFind> {
    let none = || AppError::NotFound("that link".into());
    match recognise(text).ok_or_else(|| AppError::Invalid("That isn't a music link.".into()))? {
        Recognised::Itunes { id, kind, country } => {
            let mut u = url::Url::parse(ITUNES_LOOKUP).expect("valid base url");
            u.query_pairs_mut().append_pair("id", &id);
            if let Some(c) = country {
                u.query_pairs_mut().append_pair("country", &c);
            }
            let v = get_json(http, u.as_str()).await?;
            let item = v.get("results").and_then(Value::as_array).and_then(|a| a.first()).ok_or_else(none)?;
            let artist = str_at(item, "artistName");
            match kind {
                LinkKind::Song => LinkFind::new(kind, str_at(item, "trackName"), artist),
                LinkKind::Album => LinkFind::new(kind, str_at(item, "collectionName"), artist),
                LinkKind::Artist => LinkFind::new(kind, artist, ""),
            }
            .ok_or_else(none)
        }
        Recognised::Deezer { id, kind } => {
            let path = match kind {
                LinkKind::Song => "track",
                LinkKind::Album => "album",
                LinkKind::Artist => "artist",
            };
            let v = get_json(http, &format!("{DEEZER_API}/{path}/{id}")).await?;
            if v.get("error").is_some() {
                return Err(none());
            }
            let artist = v.get("artist").map(|a| str_at(a, "name")).unwrap_or("");
            match kind {
                LinkKind::Artist => LinkFind::new(kind, str_at(&v, "name"), ""),
                _ => LinkFind::new(kind, str_at(&v, "title"), artist),
            }
            .ok_or_else(none)
        }
        Recognised::ArtistPage { url } => {
            let mut u = url::Url::parse(ARTIST_PAGE_DETAILS).expect("valid base url");
            u.query_pairs_mut().append_pair("url", &url);
            let v = get_json(http, u.as_str()).await?;
            LinkFind::new(LinkKind::Artist, str_at(&v, "title"), "").ok_or_else(none)
        }
        Recognised::Odesli { url } => {
            let mut u = url::Url::parse(ODESLI_API).expect("valid base url");
            u.query_pairs_mut().append_pair("url", &url);
            let v = get_json(http, u.as_str()).await?;
            odesli_find(&v).ok_or_else(none)
        }
    }
}

/// Stores whose entries carry the song's own name and artist. A video
/// site's carries the video's title and the channel ("Song (Official
/// Video)" by "ArtistVEVO"), which Search won't find.
const CATALOGUES: &[&str] = &["appleMusic", "itunes", "spotify", "deezer", "tidal", "amazonMusic"];

/// The entity a song.link answer is about, as a store lists it when one does.
pub fn odesli_find(v: &Value) -> Option<LinkFind> {
    let entities = v.get("entitiesByUniqueId")?;
    let listed = CATALOGUES
        .iter()
        .filter_map(|p| v.get("linksByPlatform")?.get(*p)?.get("entityUniqueId")?.as_str())
        .find(|id| entities.get(*id).is_some_and(|e| !str_at(e, "title").trim().is_empty()));
    let id = listed.or_else(|| v.get("entityUniqueId").and_then(Value::as_str))?;
    let e = entities.get(id)?;
    let kind = match str_at(e, "type") {
        "song" => LinkKind::Song,
        "album" => LinkKind::Album,
        _ => return None,
    };
    if listed.is_some() {
        return LinkFind::new(kind, str_at(e, "title"), str_at(e, "artistName"));
    }
    // Only the video: its channel's name less "- Topic" or "VEVO", and the
    // title less the artist it often starts with.
    let channel = str_at(e, "artistName").trim();
    let artist = channel.strip_suffix(" - Topic").or_else(|| channel.strip_suffix("VEVO")).unwrap_or(channel).trim();
    let title = str_at(e, "title").trim();
    let title = [" - ", " – "]
        .iter()
        .find_map(|sep| title.split_once(sep).filter(|(a, t)| !artist.is_empty() && a.trim().eq_ignore_ascii_case(artist) && !t.trim().is_empty()).map(|(_, t)| t))
        .unwrap_or(title);
    LinkFind::new(kind, title, artist)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artistinfo::http::HttpResponse;
    use async_trait::async_trait;
    use parking_lot::Mutex;

    struct Fake {
        asked: Mutex<Vec<String>>,
        answer: (u16, &'static str),
    }

    #[async_trait]
    impl InfoHttp for Fake {
        async fn get(&self, url: &str, _h: &[(&'static str, String)]) -> AppResult<HttpResponse> {
            self.asked.lock().push(url.to_string());
            Ok(HttpResponse { status: self.answer.0, body: self.answer.1.as_bytes().to_vec().into(), ..Default::default() })
        }
    }

    fn fake(status: u16, body: &'static str) -> Fake {
        Fake { asked: Mutex::new(Vec::new()), answer: (status, body) }
    }

    #[test]
    fn reads_the_known_hosts_and_nothing_else() {
        for ok in [
            "https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC?si=abc",
            "https://open.spotify.com/intl-de/album/1ATL5GLyefJaxhQzSPVrLX",
            "open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC",
            "https://music.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://youtu.be/dQw4w9WgXcQ",
            "https://tidal.com/browse/track/12345",
            "https://song.link/s/4uLU6hMCjMI75M1A2tKUQC",
            "  https://www.deezer.com/en/track/3135556  ",
        ] {
            assert!(is_music_link(ok), "{ok}");
        }
        for not in [
            "juice wrld",
            "https://example.com/track/1",
            "https://open.spotify.com/",
            "ftp://open.spotify.com/track/1",
            "https://open.spotify.com.evil.example/track/1",
            "https://open.spotify.com/track/1 and more",
        ] {
            assert!(!is_music_link(not), "{not}");
        }
    }

    #[test]
    fn store_links_with_numbers_use_the_stores_own_lookup() {
        assert_eq!(
            recognise("https://music.apple.com/us/album/blinding-lights/1499378108?i=1499378615"),
            Some(Recognised::Itunes { id: "1499378615".into(), kind: LinkKind::Song, country: Some("us".into()) })
        );
        assert_eq!(
            recognise("https://music.apple.com/us/album/after-hours/1499378108"),
            Some(Recognised::Itunes { id: "1499378108".into(), kind: LinkKind::Album, country: Some("us".into()) })
        );
        assert_eq!(
            recognise("https://music.apple.com/us/artist/the-weeknd/479756766"),
            Some(Recognised::Itunes { id: "479756766".into(), kind: LinkKind::Artist, country: Some("us".into()) })
        );
        assert_eq!(
            recognise("https://music.apple.com/album/x/5"),
            Some(Recognised::Itunes { id: "5".into(), kind: LinkKind::Album, country: None })
        );
        assert_eq!(
            recognise("https://open.spotify.com/intl-fr/artist/1Xyo4u8uXC1ZmMpatF05PJ?si=q"),
            Some(Recognised::ArtistPage { url: "https://open.spotify.com/intl-fr/artist/1Xyo4u8uXC1ZmMpatF05PJ?si=q".into() })
        );
        assert_eq!(recognise("https://www.deezer.com/fr/album/302127"), Some(Recognised::Deezer { id: "302127".into(), kind: LinkKind::Album }));
        // Fragments are dropped before the link goes anywhere.
        assert_eq!(
            recognise("https://open.spotify.com/track/abc#x"),
            Some(Recognised::Odesli { url: "https://open.spotify.com/track/abc".into() })
        );
    }

    #[tokio::test]
    async fn a_song_link_becomes_artist_and_title() {
        let http = fake(
            200,
            r#"{"entityUniqueId":"S::1","entitiesByUniqueId":{"S::1":{"type":"song","title":"Lucid Dreams","artistName":"Juice WRLD"}}}"#,
        );
        let f = find(&http, "https://open.spotify.com/track/285pBltuF7vW8TeWk8hdRR").await.unwrap();
        assert_eq!(f, LinkFind { kind: LinkKind::Song, title: "Lucid Dreams".into(), artist: "Juice WRLD".into(), query: "Juice WRLD Lucid Dreams".into() });
        let asked = http.asked.lock()[0].clone();
        assert!(asked.starts_with(ODESLI_API) && asked.contains("url=https%3A%2F%2Fopen.spotify.com%2Ftrack%2F285pBltuF7vW8TeWk8hdRR"), "{asked}");
    }

    #[test]
    fn a_video_link_is_searched_by_the_song_a_store_lists() {
        let v: Value = serde_json::from_str(
            r#"{"entityUniqueId":"YOUTUBE_VIDEO::x","linksByPlatform":{"youtube":{"entityUniqueId":"YOUTUBE_VIDEO::x"},"appleMusic":{"entityUniqueId":"ITUNES_SONG::1"}},
                "entitiesByUniqueId":{"YOUTUBE_VIDEO::x":{"type":"song","title":"Mara Venn - Night Drive (Official Music Video)","artistName":"MaraVennVEVO"},
                "ITUNES_SONG::1":{"type":"song","title":"Night Drive","artistName":"Mara Venn"}}}"#,
        )
        .unwrap();
        assert_eq!(odesli_find(&v).unwrap().query, "Mara Venn Night Drive");
        // Only the video: the channel and the title are cleaned up.
        let v: Value = serde_json::from_str(
            r#"{"entityUniqueId":"Y::x","entitiesByUniqueId":{"Y::x":{"type":"song","title":"Mara Venn - Night Drive (Official Music Video)","artistName":"Mara Venn - Topic"}}}"#,
        )
        .unwrap();
        assert_eq!(odesli_find(&v).unwrap().query, "Mara Venn Night Drive");
    }

    #[test]
    fn the_words_searched_are_the_lead_artist_and_the_plain_title() {
        let q = |t: &str, a: &str| LinkFind::new(LinkKind::Song, t, a).unwrap().query;
        assert_eq!(q("Carnival", "Kanye West, Ty Dolla $ign & Rich The Kid"), "Kanye West Carnival");
        assert_eq!(q("Wolves (feat. Vic Mensa) - Remastered 2016", "Kanye West"), "Kanye West Wolves");
        assert_eq!(q("Bound 2 [Explicit]", "Kanye West feat. Charlie Wilson"), "Kanye West Bound 2");
        // Brackets that are part of the name stay.
        assert_eq!(q("Ghost Town (Live)", "Kanye West"), "Kanye West Ghost Town (Live)");
        // Another recording keeps its name; a note on which release doesn't.
        assert_eq!(q("Paper Hearts (Mara's Version)", "Mara Venn"), "Mara Venn Paper Hearts (Mara's Version)");
        assert_eq!(q("Low Tide - Acoustic Version", "Mara Venn"), "Mara Venn Low Tide - Acoustic Version");
        assert_eq!(q("Low Tide (Album Version)", "Mara Venn"), "Mara Venn Low Tide");
        assert_eq!(q("Night Drive (Official Music Video)", "Mara Venn"), "Mara Venn Night Drive");
        assert_eq!(q("Night Drive (Official Remix)", "Mara Venn"), "Mara Venn Night Drive (Official Remix)");
        assert_eq!(q("Night Drive (Audiotree Live)", "Mara Venn"), "Mara Venn Night Drive (Audiotree Live)");
        assert_eq!(q("Night Drive [Lyric Video]", "Mara Venn"), "Mara Venn Night Drive");
        assert_eq!(q("Simon & Garfunkel Song", "Simon & Garfunkel"), "Simon Simon & Garfunkel Song");
        assert_eq!(q("(feat. X)", "A"), "A (feat. X)");
        // Letters whose lower case is longer don't move the cut.
        assert_eq!(q("Song", "İlhan & Friends"), "İlhan Song");
        // The title shown keeps every word.
        assert_eq!(LinkFind::new(LinkKind::Song, "Wolves (feat. Vic Mensa)", "Kanye West").unwrap().title, "Wolves (feat. Vic Mensa)");
    }

    #[tokio::test]
    async fn apple_and_deezer_links_read_the_store() {
        let http = fake(200, r#"{"resultCount":1,"results":[{"trackName":"Blinding Lights","artistName":"The Weeknd","collectionName":"After Hours"}]}"#);
        let f = find(&http, "https://music.apple.com/us/album/x/1?i=2").await.unwrap();
        assert_eq!((f.kind, f.query.as_str()), (LinkKind::Song, "The Weeknd Blinding Lights"));
        assert!(http.asked.lock()[0].starts_with(ITUNES_LOOKUP));

        let http = fake(200, r#"{"title":"The Weeknd","type":"rich"}"#);
        let f = find(&http, "https://open.spotify.com/artist/1Xyo4u8uXC1ZmMpatF05PJ").await.unwrap();
        assert_eq!((f.kind, f.query.as_str()), (LinkKind::Artist, "The Weeknd"));
        assert!(http.asked.lock()[0].starts_with(ARTIST_PAGE_DETAILS));

        let http = fake(200, r#"{"id":27,"name":"Daft Punk"}"#);
        let f = find(&http, "https://www.deezer.com/artist/27").await.unwrap();
        assert_eq!((f.kind, f.query.as_str()), (LinkKind::Artist, "Daft Punk"));
        assert_eq!(http.asked.lock()[0], format!("{DEEZER_API}/artist/27"));
    }

    #[tokio::test]
    async fn an_unknown_link_or_a_failing_service_says_so() {
        let gone = fake(404, "{}");
        assert!(matches!(find(&gone, "https://open.spotify.com/track/nope").await, Err(AppError::NotFound(_))));
        let down = fake(503, "");
        assert!(matches!(find(&down, "https://open.spotify.com/track/x").await, Err(AppError::Network(_))));
        let deezer_gone = fake(200, r#"{"error":{"type":"DataException"}}"#);
        assert!(matches!(find(&deezer_gone, "https://www.deezer.com/track/1").await, Err(AppError::NotFound(_))));
        let empty = fake(200, r#"{"entityUniqueId":"S::1","entitiesByUniqueId":{"S::1":{"type":"song","title":" ","artistName":"x"}}}"#);
        assert!(matches!(find(&empty, "https://song.link/s/1").await, Err(AppError::NotFound(_))));
        assert!(matches!(find(&empty, "not a link").await, Err(AppError::Invalid(_))));
    }
}
