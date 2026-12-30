//! Songs taken off the connected account's lists, taken off here too
//! (setting `streamingRemove`).
//!
//! A read that saw a whole list notes the songs that were on it last time
//! and aren't now ([`before`], then [`note`]). Sending then takes them off
//! ([`plan`]), within limits:
//! - only songs bringing music over put there itself (`ours`); one that was
//!   liked already stays liked, and so does one whose stars were changed;
//! - never one another list that was brought over still wants;
//! - more than a tenth of a list at once waits for a yes ([`agree`]) or a
//!   no ([`keep`]).

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use super::bring::{brought, liked_target, liking, list_target, rated_copy};
use crate::db::likes::LIKED_RATING;
use crate::error::AppResult;

/// How a song on an imported list is known: its key, the service's id for
/// it, and the library song it's matched to.
type Row = (String, Option<String>, Option<String>);

/// A list as it was before a read.
pub struct Was {
    target: String,
    rows: Vec<Row>,
}

/// The songs of a target's imported list (`liked:<source>` or
/// `pl:<source>:<name>`).
fn rows(c: &Connection, target: &str) -> AppResult<Vec<Row>> {
    let get = |r: &rusqlite::Row| Ok((r.get(0)?, r.get(1)?, r.get(2)?));
    let track = "s.song_key, s.service_id, CASE WHEN s.status = 'matched' THEN s.track_id END";
    if let Some(source) = target.strip_prefix("liked:") {
        let mut st = c.prepare_cached(&format!("SELECT {track} FROM import_likes l JOIN import_songs s ON s.id = l.song_id WHERE l.source = ?1"))?;
        return Ok(st.query_map([source], get)?.collect::<Result<_, _>>()?);
    }
    let Some((source, key)) = target.strip_prefix("pl:").and_then(|t| t.split_once(':')) else { return Ok(Vec::new()) };
    let mut st = c.prepare_cached(&format!(
        "SELECT {track} FROM import_playlists p JOIN import_playlist_items i ON i.playlist_id = p.id JOIN import_songs s ON s.id = i.song_id
         WHERE p.source = ?1 AND p.name_key = ?2"
    ))?;
    Ok(st.query_map([source, key], get)?.collect::<Result<_, _>>()?)
}

/// The lists about to be read in whole, as they are now. `lists` are name
/// keys; one that shared its name with another is left out, since those are
/// told apart only by their order.
pub fn before(c: &Connection, source: &str, lists: &[String], liked: bool) -> AppResult<Vec<Was>> {
    if !brought(c)?.iter().any(|s| s == source) {
        return Ok(Vec::new());
    }
    let mut targets = Vec::new();
    if liked {
        targets.push(liked_target(source));
    }
    for key in lists {
        let twin: bool = c.query_row(
            "SELECT EXISTS (SELECT 1 FROM import_playlists WHERE source = ?1 AND name_key = ?2)",
            params![source, super::store::name_key(&format!("{key} (2)"))],
            |r| r.get(0),
        )?;
        if !twin {
            targets.push(list_target(source, key));
        }
    }
    targets.into_iter().map(|target| Ok(Was { rows: rows(c, &target)?, target })).collect()
}

/// Notes what left since `was`, and forgets what came back. Returns how
/// many songs left.
pub fn note(c: &Connection, was: &[Was], now_ms: i64) -> AppResult<usize> {
    let mut left = 0;
    let mut ins = c.prepare_cached("INSERT OR IGNORE INTO import_bring_leaving (target, track_id, left_at) VALUES (?1, ?2, ?3)")?;
    let mut back = c.prepare_cached("DELETE FROM import_bring_leaving WHERE target = ?1 AND track_id = ?2")?;
    for w in was {
        let now = rows(c, &w.target)?;
        let keys: HashSet<&str> = now.iter().map(|r| r.0.as_str()).collect();
        let ids: HashSet<&str> = now.iter().filter_map(|r| r.1.as_deref()).collect();
        for (key, id, track) in &w.rows {
            let Some(track) = track else { continue };
            // Renamed there is still there.
            if !keys.contains(key.as_str()) && !id.as_deref().is_some_and(|i| ids.contains(i)) {
                left += ins.execute(params![w.target, track, now_ms])?;
            }
        }
        for t in now.iter().filter_map(|r| r.2.as_deref()) {
            back.execute(params![w.target, t])?;
        }
    }
    Ok(left)
}

/// What to do about the songs that left one list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Leaving {
    pub target: String,
    pub name: String,
    /// The server playlist; None for liked songs.
    pub playlist_id: Option<String>,
    /// Take these off now.
    pub take: Vec<String>,
    /// Too many to take off without asking.
    pub held: Vec<String>,
    /// Songs bringing music over sent to this list.
    pub of: u64,
    /// The noted songs settled once `take` is done, with the songs of
    /// `take`: nothing is sent for them again until they come back there.
    settled: Vec<String>,
    /// Noted, but wanted again: only the note goes.
    stays: Vec<String>,
}

/// The most songs taken off a list of `of` without asking: a tenth, and
/// always at least one.
pub fn limit(of: u64) -> usize {
    of.div_ceil(10).max(1) as usize
}

fn both(c: &Connection, id: &str, explicit_ok: bool) -> AppResult<[String; 2]> {
    Ok([id.to_string(), rated_copy(c, id, explicit_ok)?])
}

/// What the brought lists still want at `target`. Liked songs are one list
/// here, whichever source liked them.
fn wanted(c: &Connection, target: &str, explicit_ok: bool) -> AppResult<HashSet<String>> {
    let targets = if target.starts_with("liked:") { liking(c)?.iter().map(|s| liked_target(s)).collect() } else { vec![target.to_string()] };
    let mut out = HashSet::new();
    for t in &targets {
        for id in rows(c, t)?.into_iter().filter_map(|r| r.2) {
            out.extend(both(c, &id, explicit_ok)?);
        }
    }
    Ok(out)
}

/// The lists songs left, and what to do about each.
pub fn plan(c: &Connection, explicit_ok: bool) -> AppResult<Vec<Leaving>> {
    let mut st = c.prepare_cached("SELECT target, track_id, agreed FROM import_bring_leaving ORDER BY target, left_at, track_id")?;
    let noted: Vec<(String, String, bool)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<_, _>>()?;
    let mut out: Vec<Leaving> = Vec::new();
    for group in noted.chunk_by(|a, b| a.0 == b.0) {
        let target = &group[0].0;
        let mut l = Leaving { target: target.clone(), name: "Liked songs".into(), ..Default::default() };
        let is_list = target.starts_with("pl:");
        if is_list {
            let made: Option<(String, Option<String>)> =
                c.query_row("SELECT name, playlist_id FROM import_bring_lists WHERE target = ?1 AND gone = 0", [target], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            match made {
                Some((name, Some(id))) => (l.name, l.playlist_id) = (name, Some(id)),
                // Never made, or deleted by the user: nothing to take off.
                _ => {
                    l.settled = group.iter().map(|g| g.1.clone()).collect();
                    out.push(l);
                    continue;
                }
            }
        }
        let mut st = c.prepare_cached("SELECT track_id, ours FROM import_bring_applied WHERE target = ?1")?;
        let sent: Vec<(String, bool)> = st.query_map([target], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
        l.of = sent.len() as u64;
        let ours: HashSet<&str> = sent.iter().filter(|s| s.1).map(|s| s.0.as_str()).collect();
        let want = wanted(c, target, explicit_ok)?;
        let (mut asked, mut unasked) = (Vec::new(), Vec::new());
        for (_, id, agreed) in group {
            let copies = both(c, id, explicit_ok)?;
            if copies.iter().any(|t| want.contains(t)) {
                l.stays.push(id.clone());
                continue;
            }
            let mut mine = None;
            for t in copies.iter().filter(|t| ours.contains(t.as_str())) {
                let rating: Option<Option<f64>> = c.query_row("SELECT user_rating FROM tracks WHERE id = ?1", [t], |r| r.get(0)).optional()?;
                // Gone from the library, or the stars are the user's own now.
                if rating.is_some_and(|r| is_list || r == Some(LIKED_RATING)) {
                    mine = Some(t.clone());
                    break;
                }
            }
            match mine {
                None => l.settled.push(id.clone()),
                Some(t) if *agreed => asked.push((id.clone(), t)),
                Some(t) => unasked.push((id.clone(), t)),
            }
        }
        if unasked.len() > limit(l.of) {
            l.held = unasked.into_iter().map(|u| u.1).collect();
        } else {
            asked.extend(unasked);
        }
        for (id, t) in asked {
            l.settled.push(id);
            if !l.take.contains(&t) {
                l.take.push(t);
            }
        }
        out.push(l);
    }
    Ok(out)
}

/// Remember that a list's songs were taken off.
pub fn done(c: &mut Connection, l: &Leaving) -> AppResult<()> {
    let tx = c.transaction()?;
    for id in l.settled.iter().chain(&l.stays) {
        tx.execute("DELETE FROM import_bring_leaving WHERE target = ?1 AND track_id = ?2", params![l.target, id])?;
    }
    for id in l.settled.iter().chain(&l.take) {
        tx.execute("DELETE FROM import_bring_applied WHERE target = ?1 AND track_id = ?2", params![l.target, id])?;
    }
    tx.commit()?;
    Ok(())
}

/// Yes: take them off, however many.
pub fn agree(c: &Connection, target: &str) -> AppResult<()> {
    c.execute("UPDATE import_bring_leaving SET agreed = 1 WHERE target = ?1", [target])?;
    Ok(())
}

/// No: they stay, and are the user's from now on.
pub fn keep(c: &mut Connection, target: &str, explicit_ok: bool) -> AppResult<()> {
    let held: Vec<String> = plan(c, explicit_ok)?.into_iter().filter(|l| l.target == target).flat_map(|l| l.held).collect();
    let tx = c.transaction()?;
    for id in &held {
        tx.execute("UPDATE import_bring_applied SET ours = 0 WHERE target = ?1 AND track_id = ?2", params![target, id])?;
    }
    tx.execute("DELETE FROM import_bring_leaving WHERE target = ?1 AND agreed = 0", [target])?;
    tx.commit()?;
    Ok(())
}

/// A list waiting for a yes or a no.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LeavingAsk {
    pub target: String,
    /// The playlist's name; None for liked songs.
    pub name: Option<String>,
    pub songs: u64,
    pub of: u64,
}

pub fn asks(c: &Connection, explicit_ok: bool) -> AppResult<Vec<LeavingAsk>> {
    Ok(plan(c, explicit_ok)?
        .into_iter()
        .filter(|l| !l.held.is_empty())
        .map(|l| LeavingAsk { name: l.playlist_id.is_some().then_some(l.name), songs: l.held.len() as u64, of: l.of, target: l.target })
        .collect())
}
