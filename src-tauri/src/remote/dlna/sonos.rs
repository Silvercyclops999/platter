//! Sonos rooms as the picker shows them: one row for each thing Sonos plays
//! as one.
//!
//! Every Sonos speaker answers the search on its own, but a stereo pair, a
//! home theater set (soundbar with surrounds or a sub) and rooms grouped in
//! the Sonos app play through one speaker, the group's coordinator. Asking
//! any other speaker of the set to play fails, and listing them all shows
//! the same room several times.
//!
//! Any Sonos speaker tells the layout of the whole system
//! (`ZoneGroupTopology` `GetZoneGroupState`): each group, its coordinator,
//! and its members with their room name, where the hidden half of a pair
//! is marked `Invisible="1"` and surrounds and subs are `Satellite`
//! elements under their soundbar. Only the found speakers' own ids and room
//! names are taken from it; Platter never contacts an address it lists.
//!
//! When the layout can't be read, speakers sharing a room name are still
//! shown once.

use std::collections::HashMap;
use std::net::IpAddr;

use super::DlnaDevice;
use super::soap::Soap;
use crate::remote::xml;

/// One speaker in the layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Zone {
    /// `RINCON_...`, the speaker's UDN.
    pub uuid: String,
    pub room: String,
    /// The hidden half of a stereo pair, a bridge or a boost.
    pub invisible: bool,
    /// A surround or sub under a soundbar.
    pub satellite: bool,
    /// Its speakers' channels when it leads a bonded set
    /// (`RINCON_a:LF,LF;RINCON_b:RF,RF` for a pair, `...;RINCON_c:SW` with
    /// a sub).
    pub channels: Option<String>,
}

/// One group: what plays together, and the speaker that runs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub coordinator: String,
    pub zones: Vec<Zone>,
}

/// A speaker folded into another's row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub udn: String,
    /// Its address, when it was found too.
    pub ip: Option<IpAddr>,
}

/// What a row stands for besides its own speaker.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Set {
    /// Rooms playing together (1 for a room on its own).
    pub rooms: usize,
    /// The room has a second speaker as a stereo pair.
    pub pair: bool,
    /// The room has surrounds (and maybe a sub).
    pub surround: bool,
    /// The room has a sub.
    pub sub: bool,
    /// The other speakers of the set.
    pub members: Vec<Member>,
    /// Without the layout: speakers in the room other than the lead and subs.
    pub others: usize,
}

impl Set {
    /// The line under the name.
    pub fn label(&self, model: Option<&str>) -> String {
        let model = model.and_then(super::names::clean).unwrap_or_else(|| "Sonos".into());
        if self.rooms > 1 {
            format!("{} Sonos rooms together", self.rooms)
        } else if self.surround {
            format!("{model} with surround")
        } else if self.pair {
            format!("{model} stereo pair")
        } else if self.sub {
            format!("{model} with Sub")
        } else {
            model
        }
    }
}

/// The groups in a `ZoneGroupState` document (already unescaped from the
/// answer). Older systems leave out the `ZoneGroups` wrapper; that reads
/// the same.
pub fn parse_groups(state: &str) -> Vec<Group> {
    let mut out: Vec<Group> = Vec::new();
    for e in xml::elements(state) {
        match e.name.as_str() {
            "ZoneGroup" => {
                if let Some(c) = e.get("Coordinator").filter(|c| !c.is_empty()) {
                    out.push(Group { coordinator: c.to_string(), zones: Vec::new() });
                }
            }
            "ZoneGroupMember" | "Satellite" => {
                let (Some(g), Some(uuid)) = (out.last_mut(), e.get("UUID").filter(|u| !u.is_empty())) else { continue };
                g.zones.push(Zone {
                    uuid: uuid.to_string(),
                    room: e.get("ZoneName").unwrap_or("").trim().to_string(),
                    invisible: e.get("Invisible") == Some("1") || e.get("IsZoneBridge") == Some("1"),
                    satellite: e.name == "Satellite",
                    channels: e.get("ChannelMapSet").or(e.get("HTSatChanMapSet")).filter(|c| !c.is_empty()).map(str::to_string),
                });
            }
            _ => {}
        }
    }
    out
}

/// The layout of every Sonos system among `devices` (usually one): asked
/// of one speaker, then of a speaker that layout doesn't cover, if any.
/// Three asks at most.
pub async fn groups(soap: &Soap, devices: &[DlnaDevice], wait: std::time::Duration) -> Vec<Group> {
    let until = tokio::time::Instant::now() + wait;
    let mut out: Vec<Group> = Vec::new();
    let mut asked: Vec<&str> = Vec::new();
    for _ in 0..3 {
        let covered = |udn: &str| out.iter().any(|g| g.zones.iter().any(|z| z.uuid == udn));
        let Some(d) = devices.iter().find(|d| d.topology.is_some() && !covered(d.udn()) && !asked.contains(&d.udn())) else { break };
        asked.push(d.udn());
        let Some(svc) = &d.topology else { continue };
        // What was read before the time ran out is kept.
        if let Ok(Ok(r)) = tokio::time::timeout_at(until, soap.call(svc, "GetZoneGroupState", &[])).await
            && let Some(state) = super::text(&r, "ZoneGroupState")
        {
            for g in parse_groups(&state) {
                if !out.iter().any(|o| o.coordinator == g.coordinator) {
                    out.push(g);
                }
            }
        }
    }
    out
}

/// A fresh layout, plus the groups of the last one whose speakers it
/// doesn't cover (another Sonos system that didn't answer this time).
/// Each group comes with when it was read, which is kept as it is.
pub fn merge_layouts<T>(fresh: Vec<(T, Group)>, cached: Vec<(T, Group)>) -> Vec<(T, Group)> {
    let covered =
        |g: &Group| g.zones.iter().any(|z| fresh.iter().any(|(_, f)| f.zones.iter().any(|y| y.uuid == z.uuid)));
    let keep: Vec<(T, Group)> = cached.into_iter().filter(|(_, g)| !covered(g)).collect();
    let mut out = fresh;
    out.extend(keep);
    out
}

/// "Kitchen", "Kitchen + Den", "Kitchen + 2 more".
fn group_name(rooms: &[&str]) -> String {
    match rooms {
        [] => String::new(),
        [one] => one.to_string(),
        [a, b] => format!("{a} + {b}"),
        [a, rest @ ..] => format!("{a} + {} more", rest.len()),
    }
}

fn member(by_udn: &HashMap<String, DlnaDevice>, udn: &str) -> Member {
    Member { udn: udn.to_string(), ip: by_udn.get(udn).and_then(DlnaDevice::ip) }
}

/// The found renderers with Sonos speakers arranged as Sonos plays them:
/// one row per group, on its coordinator, named after its rooms; the other
/// speakers of a pair, set or group are folded into it. Other renderers
/// pass through as they are.
pub fn arrange(devices: Vec<DlnaDevice>, groups: &[Group]) -> Vec<DlnaDevice> {
    let (sonos, mut out): (Vec<DlnaDevice>, Vec<DlnaDevice>) = devices.into_iter().partition(DlnaDevice::is_sonos);
    if sonos.is_empty() {
        return out;
    }
    let mut by_udn: HashMap<String, DlnaDevice> = sonos.iter().map(|d| (d.udn().to_string(), d.clone())).collect();
    let mut placed: Vec<String> = Vec::new();
    for g in groups {
        let visible: Vec<&Zone> = g.zones.iter().filter(|z| !z.invisible && !z.satellite).collect();
        // A group of only hidden speakers (a bridge) plays nothing.
        if visible.is_empty() {
            placed.extend(g.zones.iter().map(|z| z.uuid.clone()));
            continue;
        }
        placed.extend(g.zones.iter().map(|z| z.uuid.clone()));
        let Some(lead) = by_udn.get(&g.coordinator).cloned() else {
            // The speaker running the group wasn't found (yet): the others
            // can't play on their own, so the group has no row until it is.
            continue;
        };
        let mut rooms: Vec<&str> = Vec::new();
        let first = g.zones.iter().find(|z| z.uuid == g.coordinator).map(|z| z.room.as_str()).filter(|r| !r.is_empty());
        for r in first.into_iter().chain(visible.iter().map(|z| z.room.as_str())) {
            if !r.is_empty() && !rooms.contains(&r) {
                rooms.push(r);
            }
        }
        let map = g.zones.iter().find(|z| z.uuid == g.coordinator).and_then(|z| z.channels.as_deref()).unwrap_or("");
        let has = |ch: &str| map.split(';').filter_map(|p| p.split_once(':')).any(|(_, c)| c.split(',').any(|x| x == ch));
        let set = Set {
            rooms: rooms.len().max(1),
            // Left and right on two speakers.
            pair: map.split(';').filter_map(|p| p.split_once(':')).any(|(_, c)| c == "LF,LF") && has("RF"),
            // A sub on its own is a satellite too: the channels tell them apart.
            surround: if map.is_empty() { g.zones.iter().any(|z| z.satellite) } else { has("LR") || has("RR") },
            sub: has("SW"),
            members: g.zones.iter().filter(|z| z.uuid != g.coordinator).map(|z| member(&by_udn, &z.uuid)).collect(),
            others: 0,
        };
        let mut row = lead;
        if !rooms.is_empty() {
            row.name = group_name(&rooms);
        }
        row.set = Some(set);
        by_udn.remove(&g.coordinator);
        out.push(row);
    }
    // Speakers the layout didn't cover: one row per room name, on the
    // speaker most likely to run the room (a soundbar or amp before a
    // surround, never a sub).
    let mut rest: Vec<DlnaDevice> = sonos.into_iter().filter(|d| !placed.iter().any(|p| p == d.udn())).collect();
    rest.sort_by(|a, b| lead_rank(a).cmp(&lead_rank(b)).then_with(|| a.udn().cmp(b.udn())));
    let mut by_room: Vec<DlnaDevice> = Vec::new();
    for d in rest {
        let key = d.room.as_deref().map(str::to_lowercase);
        match by_room.iter_mut().find(|o| key.is_some() && o.room.as_deref().map(str::to_lowercase) == key) {
            Some(o) => {
                let m = Member { udn: d.udn().to_string(), ip: d.ip() };
                let same_model = o.model == d.model;
                let is_sub = model_has(&d, "sub");
                let set = o.set.get_or_insert_with(|| Set { rooms: 1, ..Set::default() });
                set.members.push(m);
                if is_sub {
                    set.sub = true;
                } else {
                    // Two of the same speaker: a pair. Anything else: a set
                    // with surrounds.
                    set.others += 1;
                    set.pair = set.others == 1 && same_model;
                    set.surround |= !same_model || set.others > 1;
                    if set.surround {
                        set.pair = false;
                    }
                }
            }
            None => by_room.push(d),
        }
    }
    out.extend(by_room);
    out
}

fn model_has(d: &DlnaDevice, word: &str) -> bool {
    d.model.as_deref().is_some_and(|m| m.to_lowercase().split_whitespace().any(|w| w.starts_with(word)))
}

/// Without the layout: which speaker of a room to play on (lowest first).
fn lead_rank(d: &DlnaDevice) -> u8 {
    const LEADS: [&str; 8] = ["arc", "beam", "ray", "playbar", "playbase", "amp", "port", "connect"];
    if model_has(d, "sub") {
        2
    } else if LEADS.iter().any(|w| model_has(d, w)) {
        0
    } else {
        1
    }
}

/// The 12-digit hardware address in a Sonos id (`RINCON_<address>01400`),
/// upper case.
pub fn hardware(udn: &str) -> Option<String> {
    let rest = udn.strip_prefix("RINCON_")?;
    let hw = rest.get(..12)?;
    hw.chars().all(|c| c.is_ascii_hexdigit()).then(|| hw.to_ascii_uppercase())
}
