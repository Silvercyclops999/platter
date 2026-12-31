//! DLNA / UPnP media renderers (receivers, smart speakers, TVs) as Listen
//! on targets.
//!
//! Found with SSDP (an `M-SEARCH` for MediaRenderer devices, answered by
//! unicast), then each device's description is read for its AVTransport,
//! RenderingControl and ConnectionManager services, and ConnectionManager's
//! `GetProtocolInfo` says which formats it takes. Playback is the renderer
//! fetching a stream URL from the Plex server: the original file when the
//! renderer takes its format, else the server's MP3 transcode. Platter keeps
//! the queue and hands the renderer the next song when one ends.
//!
//! - [`soap`]: UPnP control calls and faults.
//! - [`link`]: following and controlling it as a [`super::lan::LanLink`].
//! - [`names`]: the name and model shown for a device, without addresses or ids.
//! - [`sonos`]: one row per Sonos room or group (stereo pairs, home theater
//!   sets and grouped rooms play through one speaker).

pub mod link;
pub mod names;
pub mod soap;
pub mod sonos;

#[cfg(test)]
pub(crate) mod fake;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use parking_lot::Mutex;
use url::Url;

use super::lan::lan_player;
use super::service::ServerCtx;
use super::types::{PlayerKind, PlayerVia, RemotePlayer};
use crate::model::Track;
use crate::plex::Token;
use link::DlnaItem;

pub use link::DlnaLink;

/// The device type searched for.
pub const RENDERER: &str = "urn:schemas-upnp-org:device:MediaRenderer:1";
/// The SSDP multicast group and port.
pub const SSDP_GROUP: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(239, 255, 255, 250)), 1900);
/// How long a search listens for answers.
pub const SEARCH_WAIT: Duration = Duration::from_millis(1500);
/// How long a device's description is kept before it's read again.
const DESCRIPTION_TTL: Duration = Duration::from_secs(600);
/// Songs handed over at most (Platter feeds the renderer one at a time).
pub const MAX_ITEMS: usize = 200;

/// One UPnP service on a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// The full service type, e.g. `urn:schemas-upnp-org:service:AVTransport:1`.
    pub service_type: String,
    pub control: Url,
}

/// A renderer found on the network.
#[derive(Debug, Clone, PartialEq)]
pub struct DlnaDevice {
    /// "dlna:<UDN>".
    pub id: String,
    /// The name shown: the room name when the device has one, else its own
    /// name with any address or id taken out.
    pub name: String,
    pub model: Option<String>,
    /// The maker ("Sonos, Inc.", "Samsung Electronics").
    pub maker: Option<String>,
    /// The maker's description of it ("Samsung TV DMR").
    pub about: Option<String>,
    /// The room it's in, from the description (Sonos says this).
    pub room: Option<String>,
    pub av_transport: Service,
    pub rendering: Option<Service>,
    pub connection: Option<Service>,
    /// Sonos: the room and group layout of the whole system.
    pub topology: Option<Service>,
    /// Sonos: the volume of every room in its group at once.
    pub group_rendering: Option<Service>,
    /// The formats it takes (MIME types from `GetProtocolInfo`, lower case).
    /// Empty when it didn't say.
    pub sinks: Vec<String>,
    /// What its row stands for besides itself, set by [`sonos::arrange`].
    pub set: Option<sonos::Set>,
}

impl DlnaDevice {
    pub fn player(&self) -> RemotePlayer {
        let kind = match &self.set {
            Some(s) if s.rooms > 1 => PlayerKind::Group,
            _ if self.is_sonos() => PlayerKind::Speaker,
            _ => names::kind(&[&self.name, self.model.as_deref().unwrap_or(""), self.about.as_deref().unwrap_or("")]),
        };
        let product = match &self.set {
            Some(s) => s.label(self.model.as_deref()),
            None => names::product(self.model.as_deref(), self.maker.as_deref(), kind),
        };
        lan_player(self.id.clone(), self.name.clone(), product, kind, PlayerVia::Dlna)
    }

    /// The UDN without "uuid:" (`RINCON_...` on Sonos).
    pub fn udn(&self) -> &str {
        self.id.trim_start_matches("dlna:")
    }

    /// A Sonos speaker.
    pub fn is_sonos(&self) -> bool {
        self.topology.is_some()
            || self.udn().starts_with("RINCON_")
            || self.maker.as_deref().is_some_and(|m| m.to_ascii_lowercase().starts_with("sonos"))
    }

    /// Its address (where its controls are).
    pub fn ip(&self) -> Option<IpAddr> {
        self.av_transport.control.host_str()?.trim_matches(['[', ']']).parse().ok()
    }

    /// Its address and those of the speakers its row stands for.
    pub fn ips(&self) -> Vec<IpAddr> {
        let mut out: Vec<IpAddr> = self.ip().into_iter().collect();
        if let Some(s) = &self.set {
            out.extend(s.members.iter().filter_map(|m| m.ip));
        }
        out
    }

    /// Its UDN and those of the speakers its row stands for.
    pub fn udns(&self) -> Vec<&str> {
        let mut out = vec![self.udn()];
        if let Some(s) = &self.set {
            out.extend(s.members.iter().map(|m| m.udn.as_str()));
        }
        out
    }

    /// Hardware addresses (12 hex digits, upper case) of it and the speakers
    /// its row stands for, where the UDN carries one (Sonos).
    pub fn hardware(&self) -> Vec<String> {
        self.udns().into_iter().filter_map(sonos::hardware).collect()
    }

    /// Whether it says it takes `mime` (a renderer that didn't say is
    /// assumed to take MP3 only).
    pub fn takes(&self, mime: &str) -> bool {
        if self.sinks.is_empty() {
            return mime == "audio/mpeg";
        }
        let alias: &[&str] = match mime {
            "audio/flac" => &["audio/flac", "audio/x-flac"],
            "audio/mp4" => &["audio/mp4", "audio/x-m4a", "audio/m4a", "audio/aac"],
            "audio/wav" => &["audio/wav", "audio/x-wav", "audio/wave"],
            "audio/mpeg" => &["audio/mpeg", "audio/mp3", "audio/x-mpeg"],
            other => return self.sinks.iter().any(|s| s == other),
        };
        self.sinks.iter().any(|s| alias.contains(&s.as_str()))
    }
}

// ---------------------------------------------------------------- XML text

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// The local name of a tag (`u:Play` is `Play`).
fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

/// The raw inner text of every `<name>` element (any namespace prefix),
/// in document order. Nested elements of the same name aren't expected.
pub fn blocks<'a>(xml: &'a str, name: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(off) = xml[i..].find('<') {
        let start = i + off + 1;
        let Some(end_rel) = xml[start..].find('>') else { break };
        let tag = &xml[start..start + end_rel];
        i = start + end_rel + 1;
        if tag.starts_with('/') || tag.starts_with('?') || tag.starts_with('!') || tag.ends_with('/') {
            continue;
        }
        let tag_name = tag.split_whitespace().next().unwrap_or("");
        if local(tag_name) != name {
            continue;
        }
        // The matching close tag, with the same prefix.
        let close = format!("</{tag_name}>");
        if let Some(c) = xml[i..].find(&close) {
            out.push(&xml[i..i + c]);
            i += c + close.len();
        }
    }
    out
}

/// The text of the first `<name>` element, unescaped and trimmed.
pub fn text(xml: &str, name: &str) -> Option<String> {
    blocks(xml, name).first().map(|t| unescape(t.trim())).filter(|t| !t.is_empty())
}

// ---------------------------------------------------------------- discovery

/// The `M-SEARCH` request for renderers.
pub fn search_request() -> String {
    format!("M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 1\r\nST: {RENDERER}\r\n\r\n")
}

/// The description URL in a search answer from `from`. Only plain http on
/// the address that answered: a device can't point Platter elsewhere.
pub fn answer_location(answer: &str, from: IpAddr) -> Option<Url> {
    let mut lines = answer.split("\r\n");
    if !lines.next()?.to_ascii_uppercase().starts_with("HTTP/1.1 200") {
        return None;
    }
    let loc = lines.filter_map(|l| l.split_once(':')).find(|(k, _)| k.trim().eq_ignore_ascii_case("location")).map(|(_, v)| v.trim())?;
    let u = Url::parse(loc).ok()?;
    let host_ip: IpAddr = u.host_str()?.trim_matches(['[', ']']).parse().ok()?;
    (u.scheme() == "http" && host_ip == from).then_some(u)
}

/// A device description: the renderer and its services. None when it isn't
/// a renderer with AVTransport.
pub fn parse_description(xml: &str, location: &Url) -> Option<DlnaDevice> {
    if !blocks(xml, "deviceType").iter().any(|t| t.contains("MediaRenderer")) {
        return None;
    }
    let base = text(xml, "URLBase").and_then(|b| Url::parse(&b).ok()).unwrap_or_else(|| location.clone());
    let services = |kind: &str| -> Vec<Service> {
        blocks(xml, "service")
            .into_iter()
            .filter_map(|s| {
                let ty = text(s, "serviceType")?;
                if !ty.contains(&format!(":service:{kind}:")) {
                    return None;
                }
                let control = base.join(&text(s, "controlURL")?).ok()?;
                // Control calls stay on the device that described itself.
                (control.host_str() == location.host_str() && control.scheme() == "http").then_some(Service { service_type: ty, control })
            })
            .collect()
    };
    let av_transport = services("AVTransport").into_iter().next()?;
    // A box with a media server beside the renderer (Sonos) lists services
    // of both: take the one next to AVTransport.
    let parent = |u: &Url| u.path().rsplitn(3, '/').nth(2).map(str::to_string);
    let near = |kind: &str| -> Option<Service> {
        let all = services(kind);
        let mine = parent(&av_transport.control);
        all.iter().find(|s| mine.is_some() && parent(&s.control) == mine).cloned().or_else(|| all.into_iter().next())
    };
    let udn = text(xml, "UDN")?;
    let model = text(xml, "modelName");
    let room = text(xml, "roomName");
    let name = room
        .as_deref()
        .and_then(names::clean)
        .or_else(|| text(xml, "friendlyName").as_deref().and_then(names::clean))
        .or_else(|| model.as_deref().and_then(names::clean))
        .unwrap_or_else(|| "Speaker".into());
    Some(DlnaDevice {
        id: format!("dlna:{}", udn.trim_start_matches("uuid:")),
        name,
        model,
        maker: text(xml, "manufacturer"),
        about: text(xml, "modelDescription"),
        room,
        rendering: near("RenderingControl"),
        connection: near("ConnectionManager"),
        topology: services("ZoneGroupTopology").into_iter().next(),
        group_rendering: near("GroupRenderingControl"),
        av_transport,
        sinks: Vec::new(),
        set: None,
    })
}

/// MIME types in a `GetProtocolInfo` sink list
/// (`http-get:*:audio/flac:*,http-get:*:audio/mpeg:DLNA.ORG_PN=MP3`).
pub fn sink_types(sink: &str) -> Vec<String> {
    let mut out: Vec<String> = sink
        .split(',')
        .filter_map(|p| {
            let mut parts = p.trim().splitn(4, ':');
            let proto = parts.next()?;
            parts.next()?;
            let mime = parts.next()?.trim().to_ascii_lowercase();
            (proto == "http-get" && !mime.is_empty() && mime != "*").then_some(mime)
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Read a renderer's description and the formats it takes.
pub async fn describe(http: &reqwest::Client, soap: &soap::Soap, location: &Url) -> Option<DlnaDevice> {
    describe_all(http, soap, location).await.map(|(d, _)| d)
}

/// The description, and whether the device said what it plays. A device
/// slow to say is still listed (as MP3 only) and asked again next time.
async fn describe_all(http: &reqwest::Client, soap: &soap::Soap, location: &Url) -> Option<(DlnaDevice, bool)> {
    let body = http.get(location.clone()).timeout(Duration::from_secs(3)).send().await.ok()?.text().await.ok()?;
    let mut dev = parse_description(&body, location)?;
    let mut known = dev.connection.is_none();
    if let Some(cm) = &dev.connection
        && let Ok(Ok(r)) = tokio::time::timeout(Duration::from_secs(2), soap.call(cm, "GetProtocolInfo", &[])).await
    {
        dev.sinks = sink_types(&text(&r, "Sink").unwrap_or_default());
        known = true;
    }
    Some((dev, known))
}

/// The Sonos service announced over Bonjour.
pub const SONOS_SERVICE: &str = "_sonos._tcp.local.";
/// Where a Sonos speaker serves its description and controls.
pub const SONOS_PORT: u16 = 1400;

/// Speakers found another way than the network search: on the phone, which
/// may not send the search, Sonos speakers announce themselves over
/// Bonjour. Each address's description is then read where Sonos keeps it.
#[async_trait]
pub trait Hints: Send + Sync {
    /// Addresses of speakers seen now.
    async fn hosts(&self) -> Vec<IpAddr>;
}

/// A Sonos speaker's description at `ip`.
pub fn sonos_location(ip: IpAddr, port: u16) -> Option<Url> {
    let host = match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => format!("[{v6}]"),
    };
    Url::parse(&format!("http://{host}:{port}/xml/device_description.xml")).ok()
}

/// An address a hint may point at: a private or link-local IPv4 address
/// on this network (Bonjour answers aren't checked against who sent them).
pub fn hint_allowed(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_link_local(),
        IpAddr::V6(_) => false,
    }
}

/// The search's description URLs, then one for each hinted address no
/// search answer came from.
pub fn with_hinted(mut found: Vec<Url>, hosts: &[IpAddr], port: u16) -> Vec<Url> {
    let ip_of = |u: &Url| u.host_str().and_then(|h| h.trim_matches(['[', ']']).parse::<IpAddr>().ok());
    for ip in hosts {
        if found.iter().any(|u| ip_of(u) == Some(*ip)) {
            continue;
        }
        if let Some(u) = sonos_location(*ip, port) {
            found.push(u);
        }
    }
    found
}

/// Where renderers come from.
#[async_trait]
pub trait DlnaSource: Send + Sync {
    /// Renderers on the network now.
    async fn renderers(&self) -> Vec<DlnaDevice>;
    /// The setting turned off: forget what was found.
    fn stop(&self) {}
}

/// SSDP on this computer's network: one search each time the picker asks,
/// descriptions kept for a while.
pub struct Ssdp {
    http: reqwest::Client,
    soap: soap::Soap,
    /// Asks a Sonos speaker for the room layout (a short wait: the list
    /// shows without it).
    layout: soap::Soap,
    /// Description URLs to use instead of searching (tests).
    fixed: Option<Vec<Url>>,
    seen: Mutex<HashMap<Url, (Instant, Option<DlnaDevice>)>>,
    /// Speakers found over Bonjour (the phone).
    hints: Option<Arc<dyn Hints>>,
    /// The port hinted speakers are asked on ([`SONOS_PORT`]; tests change it).
    hint_port: u16,
    /// The last Sonos layout read, for a refresh where no speaker answers
    /// in time.
    last_layout: Mutex<Vec<(Instant, sonos::Group)>>,
    layout_ttl: Duration,
}

/// How long a Sonos layout is used once no speaker tells it any more.
const LAYOUT_TTL: Duration = Duration::from_secs(600);
/// The longest the Sonos layout may take to read.
const LAYOUT_WAIT: Duration = Duration::from_millis(2500);
/// The longest one device's description may take.
const DESCRIBE_WAIT: Duration = Duration::from_secs(6);

/// The client for devices on this network: never through a proxy, and a
/// redirect is never followed (a device can't send Platter elsewhere).
pub fn lan_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .build()
        .unwrap_or_default()
}

impl Ssdp {
    pub fn new(http: reqwest::Client) -> Self {
        Self {
            soap: soap::Soap::new(http.clone(), Duration::from_secs(4)),
            layout: soap::Soap::new(http.clone(), Duration::from_secs(2)),
            http,
            fixed: None,
            hints: None,
            hint_port: SONOS_PORT,
            seen: Mutex::default(),
            last_layout: Mutex::default(),
            layout_ttl: LAYOUT_TTL,
        }
    }

    /// Also read the speakers these hints find.
    pub fn with_hints(mut self, hints: Arc<dyn Hints>) -> Self {
        self.hints = Some(hints);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_layout_ttl(mut self, ttl: Duration) -> Self {
        self.layout_ttl = ttl;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_hint_port(mut self, port: u16) -> Self {
        self.hint_port = port;
        self
    }

    /// Devices at these description URLs, without searching.
    pub fn fixed(http: reqwest::Client, urls: Vec<Url>) -> Self {
        Self { fixed: Some(urls), ..Self::new(http) }
    }

    /// The network search and the hints side by side.
    async fn search(&self) -> Vec<Url> {
        let hinted = async {
            match &self.hints {
                Some(h) => h.hosts().await,
                None => Vec::new(),
            }
        };
        let (found, hosts) = tokio::join!(self.ssdp(), hinted);
        with_hinted(found, &hosts, self.hint_port)
    }

    async fn ssdp(&self) -> Vec<Url> {
        if let Some(f) = &self.fixed {
            return f.clone();
        }
        let Ok(sock) = tokio::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await else {
            return Vec::new();
        };
        let req = search_request();
        // UDP may drop one; ask twice.
        for _ in 0..2 {
            if let Err(e) = sock.send_to(req.as_bytes(), SSDP_GROUP).await {
                tracing::debug!("ssdp search not sent: {e}");
                return Vec::new();
            }
        }
        let mut out: Vec<Url> = Vec::new();
        let until = tokio::time::Instant::now() + SEARCH_WAIT;
        let mut buf = vec![0u8; 4096];
        while let Ok(Ok((n, from))) = tokio::time::timeout_at(until, sock.recv_from(&mut buf)).await {
            if let Some(u) = answer_location(&String::from_utf8_lossy(&buf[..n]), from.ip())
                && !out.contains(&u)
            {
                out.push(u);
            }
        }
        out
    }
}

#[async_trait]
impl DlnaSource for Ssdp {
    async fn renderers(&self) -> Vec<DlnaDevice> {
        // Descriptions are read side by side, each for a few seconds at
        // most; one that takes longer is left for the next refresh.
        let found = futures::future::join_all(self.search().await.into_iter().map(|loc| async move {
            let cached = self.seen.lock().get(&loc).filter(|(at, _)| at.elapsed() < DESCRIPTION_TTL).map(|(_, d)| d.clone());
            match cached {
                Some(d) => d,
                None => match tokio::time::timeout(DESCRIBE_WAIT, describe_all(&self.http, &self.soap, &loc)).await {
                    Ok(Some((d, true))) => {
                        self.seen.lock().insert(loc, (Instant::now(), Some(d.clone())));
                        Some(d)
                    }
                    Ok(Some((d, false))) => Some(d),
                    Ok(None) => {
                        self.seen.lock().insert(loc, (Instant::now(), None));
                        None
                    }
                    Err(_) => None,
                },
            }
        }))
        .await;
        let mut out: Vec<DlnaDevice> = Vec::new();
        for d in found.into_iter().flatten() {
            if !out.iter().any(|o| o.id == d.id) {
                out.push(d);
            }
        }
        // The layout is asked for briefly; without an answer the last one
        // read stands in.
        let fresh = if out.iter().any(|d| d.topology.is_some()) {
            sonos::groups(&self.layout, &out, LAYOUT_WAIT).await
        } else {
            Vec::new()
        };
        let groups = {
            // Each group keeps the time it was last read, so one kept over
            // from an earlier answer still goes stale.
            let mut last = self.last_layout.lock();
            let ttl = self.layout_ttl;
            last.retain(|(at, _)| at.elapsed() < ttl);
            let now = Instant::now();
            let fresh = fresh.into_iter().map(|g| (now, g)).collect();
            *last = sonos::merge_layouts(fresh, std::mem::take(&mut *last));
            last.iter().map(|(_, g)| g.clone()).collect::<Vec<_>>()
        };
        sonos::arrange(out, &groups)
    }

    fn stop(&self) {
        self.seen.lock().clear();
        self.last_layout.lock().clear();
    }
}

/// A shared source (cheap to clone into the service).
pub type SharedSource = Arc<dyn DlnaSource>;

// ---------------------------------------------------------------- plan

/// What the renderer is handed for each song: the original file when it
/// takes the format, and always the server's MP3 transcode to fall back on.
pub fn plan(server: &ServerCtx, token: &Token, client_id: &str, dev: &DlnaDevice, tracks: &[Track]) -> Vec<DlnaItem> {
    use super::cast::plan::{cast_type, on_server, transcode_mp3, with_token};
    tracks
        .iter()
        .filter(|t| on_server(server, t))
        .take(MAX_ITEMS)
        .map(|t| {
            let key = crate::sid::key(&t.id).to_string();
            let part = crate::sid::key(&t.part_key);
            let original = cast_type(t)
                .filter(|m| dev.takes(m) && part.starts_with('/'))
                .and_then(|m| Some((with_token(server.url(part).ok()?, token), m.to_string())));
            let image = t
                .thumb
                .as_deref()
                .map(crate::sid::key)
                .filter(|p| p.starts_with('/'))
                .and_then(|p| server.url(p).ok())
                .map(|u| with_token(u, token));
            DlnaItem {
                transcode: transcode_mp3(server, token, client_id, &key),
                rating_key: key,
                original,
                title: t.title.clone(),
                artist: t.track_artist.clone().unwrap_or_else(|| t.artist_title.clone()),
                album: t.album_title.clone(),
                image,
                duration_ms: t.duration_ms,
            }
        })
        .collect()
}
