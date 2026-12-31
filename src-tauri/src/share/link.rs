//! `platter://` links: `platter://<kind>/<id>[?t=<seconds>][&s=<server>]`.
//!
//! Kinds are `song`, `album`, `artist` and `playlist` (`track` is read as
//! `song`). Ids are Plex rating keys, which only mean something on the
//! server they came from, so a link carries a short tag of that server's id
//! (`s`): a hash, not the id itself. A link from another server says so
//! instead of opening whatever has the same number here.

use serde::{Deserialize, Serialize};

pub const SCHEME: &str = "platter";
/// Longest start offset a link may ask for (a day).
pub const MAX_T: u32 = 24 * 3600;
const MAX_ID: usize = 64;

/// What a share or a link points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ShareKind {
    Track,
    Album,
    Artist,
    Playlist,
}

impl ShareKind {
    /// The word in a link.
    pub fn link_word(self) -> &'static str {
        match self {
            Self::Track => "song",
            Self::Album => "album",
            Self::Artist => "artist",
            Self::Playlist => "playlist",
        }
    }

    fn from_word(w: &str) -> Option<Self> {
        match w.to_ascii_lowercase().as_str() {
            "song" | "track" => Some(Self::Track),
            "album" => Some(Self::Album),
            "artist" => Some(Self::Artist),
            "playlist" => Some(Self::Playlist),
            _ => None,
        }
    }
}

/// A parsed link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppLink {
    pub kind: ShareKind,
    pub id: String,
    /// Start offset in seconds (songs only).
    pub t: Option<u32>,
    /// Server tag, when the link has one.
    pub server: Option<String>,
}

/// Short tag for a server id: 8 hex digits of its FNV-1a hash.
pub fn server_tag(machine_id: &str) -> String {
    crate::sid::tag(machine_id)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ID && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Build a link. `t` is kept for songs only.
pub fn build(kind: ShareKind, id: &str, t: Option<u32>, machine_id: Option<&str>) -> String {
    let tag = machine_id.filter(|m| !m.is_empty()).map(server_tag);
    build_tagged(kind, id, t, tag.as_deref())
}

/// Build a link for an item id as the app keeps it: an id that carries its
/// server (`crate::sid`) goes out as the server's own id with that server's
/// tag; any other id gets `fallback_tag` (the connected server's).
pub fn for_item(kind: ShareKind, id: &str, t: Option<u32>, fallback_tag: Option<&str>) -> String {
    match crate::sid::split(id) {
        (Some(tag), key) => build_tagged(kind, key, t, Some(tag)),
        (None, key) => build_tagged(kind, key, t, fallback_tag),
    }
}

fn build_tagged(kind: ShareKind, id: &str, t: Option<u32>, tag: Option<&str>) -> String {
    let mut q = Vec::new();
    if kind == ShareKind::Track
        && let Some(t) = t
    {
        q.push(format!("t={}", t.min(MAX_T)));
    }
    if let Some(tag) = tag.filter(|t| !t.is_empty()) {
        q.push(format!("s={tag}"));
    }
    let id: String = url::form_urlencoded::byte_serialize(id.as_bytes()).collect();
    let mut s = format!("{SCHEME}://{}/{id}", kind.link_word());
    if !q.is_empty() {
        s.push('?');
        s.push_str(&q.join("&"));
    }
    s
}

/// A start offset: whole seconds, or `m:ss` / `h:mm:ss`.
fn parse_t(v: &str) -> Option<u32> {
    let v = v.trim().trim_end_matches('s');
    let mut total: u32 = 0;
    let parts: Vec<&str> = v.split(':').collect();
    if parts.len() > 3 || parts.iter().any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) || p.len() > 6) {
        return None;
    }
    for p in parts {
        total = total.checked_mul(60)?.checked_add(p.parse().ok()?)?;
    }
    (total <= MAX_T).then_some(total)
}

/// Read a link. None when it isn't a `platter://` link Platter can open.
pub fn parse(raw: &str) -> Option<AppLink> {
    let u = url::Url::parse(raw.trim()).ok()?;
    if !u.scheme().eq_ignore_ascii_case(SCHEME) {
        return None;
    }
    // platter://album/1 has the kind as the host; platter:album/1 and
    // platter:///album/1 have it in the path.
    let mut segs: Vec<String> = Vec::new();
    if let Some(h) = u.host_str().filter(|h| !h.is_empty()) {
        segs.push(h.to_string());
    }
    segs.extend(u.path().split('/').filter(|s| !s.is_empty()).map(|s| {
        percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned()
    }));
    let [kind, id] = segs.as_slice() else { return None };
    let kind = ShareKind::from_word(kind)?;
    if !valid_id(id) {
        return None;
    }
    let mut t = None;
    let mut server = None;
    for (k, v) in u.query_pairs() {
        match k.as_ref() {
            "t" if kind == ShareKind::Track => t = Some(parse_t(&v)?),
            "s" if v.len() == 8 && v.bytes().all(|b| b.is_ascii_hexdigit()) => server = Some(v.to_ascii_lowercase()),
            _ => {}
        }
    }
    Some(AppLink { kind, id: id.clone(), t, server })
}

/// Longest text an open link may carry into Search.
pub const MAX_OPEN_TEXT: usize = 2000;

/// Read `platter://open?url=<link>` (or `?text=<words>`), the link a share
/// shortcut on the phone builds from a music link another app sent. Returns
/// the link or words to put in Search. The url is taken to the end of the
/// link, so one that wasn't encoded keeps its own `&` parts.
pub fn parse_open(raw: &str) -> Option<String> {
    let u = url::Url::parse(raw.trim()).ok()?;
    if !u.scheme().eq_ignore_ascii_case(SCHEME) {
        return None;
    }
    let mut segs: Vec<&str> = u.host_str().filter(|h| !h.is_empty()).into_iter().collect();
    segs.extend(u.path().split('/').filter(|s| !s.is_empty()));
    if !matches!(segs.as_slice(), [w] if w.eq_ignore_ascii_case("open")) {
        return None;
    }
    let q = u.query()?;
    let at = if q.starts_with("url=") { Some(4) } else { q.find("&url=").map(|i| i + 5) };
    let text = match at {
        Some(i) => {
            // A `#` in a link that wasn't encoded ends the query; it's still the link's.
            let rest = match u.fragment() {
                Some(f) => format!("{}#{f}", &q[i..]),
                None => q[i..].to_string(),
            };
            percent_encoding::percent_decode_str(&rest).decode_utf8_lossy().into_owned()
        }
        None => u.query_pairs().find(|(k, _)| k == "text").map(|(_, v)| v.into_owned())?,
    };
    // Shared text can come in lines ("Listen to this" over the link).
    let text: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let text = text.trim();
    (!text.is_empty() && text.chars().count() <= MAX_OPEN_TEXT).then(|| text.to_string())
}
