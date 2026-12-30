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
    /// The room has surrounds or a sub.
    pub surround: bool,
    /// The other speakers of the set.
    pub members: Vec<Member>,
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
                });
            }
            _ => {}
        }
    }
    out
}

/// The layout, asked of the first speaker that answers (two at most).
pub async fn groups(soap: &Soap, devices: &[DlnaDevice]) -> Vec<Group> {
    for svc in devices.iter().filter_map(|d| d.topology.as_ref()).take(2) {
        if let Ok(r) = soap.call(svc, "GetZoneGroupState", &[]).await
            && let Some(state) = super::text(&r, "ZoneGroupState")
        {
            let g = parse_groups(&state);
            if !g.is_empty() {
                return g;
            }
        }
    }
    Vec::new()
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
        let Some(lead) = by_udn.get(&g.coordinator).cloned() else {
            // The speaker running the group wasn't found: its rooms can't be
            // played on reliably, so they're left as found.
            continue;
        };
        let mut rooms: Vec<&str> = Vec::new();
        let first = g.zones.iter().find(|z| z.uuid == g.coordinator).map(|z| z.room.as_str()).filter(|r| !r.is_empty());
        for r in first.into_iter().chain(visible.iter().map(|z| z.room.as_str())) {
            if !r.is_empty() && !rooms.contains(&r) {
                rooms.push(r);
            }
        }
        let lead_room = first.unwrap_or_else(|| rooms.first().copied().unwrap_or(""));
        let in_lead_room = |z: &&Zone| z.uuid != g.coordinator && z.room == lead_room;
        let set = Set {
            rooms: rooms.len().max(1),
            pair: g.zones.iter().filter(in_lead_room).any(|z| !z.satellite),
            surround: g.zones.iter().any(|z| z.satellite),
            members: g.zones.iter().filter(|z| z.uuid != g.coordinator).map(|z| member(&by_udn, &z.uuid)).collect(),
        };
        let mut row = lead;
        if !rooms.is_empty() {
            row.name = group_name(&rooms);
        }
        row.set = Some(set);
        placed.extend(g.zones.iter().map(|z| z.uuid.clone()));
        by_udn.remove(&g.coordinator);
        out.push(row);
    }
    // Speakers the layout didn't cover: one row per room name.
    let mut rest: Vec<DlnaDevice> = sonos.into_iter().filter(|d| !placed.iter().any(|p| p == d.udn())).collect();
    rest.sort_by(|a, b| a.udn().cmp(b.udn()));
    let mut by_room: Vec<DlnaDevice> = Vec::new();
    for d in rest {
        let key = d.room.as_deref().map(str::to_lowercase);
        match by_room.iter_mut().find(|o| key.is_some() && o.room.as_deref().map(str::to_lowercase) == key) {
            Some(o) => {
                let m = Member { udn: d.udn().to_string(), ip: d.ip() };
                let same_model = o.model == d.model;
                let set = o.set.get_or_insert_with(|| Set { rooms: 1, ..Set::default() });
                set.members.push(m);
                // Two of the same speaker: a pair. Anything else: a set
                // with surrounds or a sub.
                set.pair = set.members.len() == 1 && same_model;
                set.surround = !set.pair;
            }
            None => by_room.push(d),
        }
    }
    out.extend(by_room);
    out
}

/// The 12-digit hardware address in a Sonos id (`RINCON_<address>01400`),
/// upper case.
pub fn hardware(udn: &str) -> Option<String> {
    let rest = udn.strip_prefix("RINCON_")?;
    let hw = rest.get(..12)?;
    hw.chars().all(|c| c.is_ascii_hexdigit()).then(|| hw.to_ascii_uppercase())
}
