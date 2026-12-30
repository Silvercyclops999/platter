//! Radio: an endless run of songs like a seed (a song, an artist, or what
//! was just playing), 20 at a time. Neighbours come from shared tags, artist
//! similarity (tags, co-listening, Plex similar artists) and songs played
//! together; songs the server says sound like the seed (Plex's sonic
//! analysis) join in when it has any. Songs already in the queue are left
//! out in every version of them, songs heard or skipped lately come up less,
//! and the seed artist keeps to about a third of each batch.

use std::collections::{HashMap, HashSet};

use super::engine::{KNOWN, Taste, jitter, space_artists};
use super::library::Lib;

/// Songs added per refill.
pub const RADIO_BATCH: usize = 20;
/// Songs on a radio page.
pub const RADIO_PAGE_LEN: usize = 50;
/// How much favourites count for: as is, and with a steering chip.
pub const LEAN_PLAIN: f32 = 0.15;
pub const LEAN_FAMILIAR: f32 = 0.7;
pub const LEAN_NEW: f32 = -0.4;
/// Best candidates a batch is drawn from (so batches differ).
const RADIO_POOL: usize = 300;
/// What sounding most like the seed adds to a song's score.
const SOUNDS_ALIKE: f32 = 0.5;
/// Most songs by one artist in a batch (the seed artist may have more).
const PER_ARTIST: usize = 3;

/// What a radio starts from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seed {
    Track(String),
    Artist(String),
    /// Songs that were playing (keep playing similar music).
    Tracks(Vec<String>),
}

impl Seed {
    /// From a radio context id: `track:<id>` or `artist:<id>`.
    pub fn parse(id: &str) -> Option<Seed> {
        if let Some(t) = id.strip_prefix("track:") {
            return Some(Seed::Track(t.to_string()));
        }
        id.strip_prefix("artist:").map(|a| Seed::Artist(a.to_string()))
    }
}

/// The next batch. `avoid`: track ids already queued or just played.
/// `first`: this starts the radio (a song radio opens with its song).
/// `lean`: what being a favourite adds to a song's score. `near`: songs the
/// server says sound like the seed, closest first.
#[allow(clippy::too_many_arguments)]
pub fn batch(lib: &Lib, taste: &Taste, seed: &Seed, near: &[String], avoid: &HashSet<String>, n: usize, salt: u64, first: bool, lean: f32) -> Vec<u32> {
    let seeds: Vec<u32> = match seed {
        Seed::Track(id) => lib.index.get(id).copied().into_iter().collect(),
        Seed::Artist(id) => lib
            .artists
            .iter()
            .position(|a| a.id == *id)
            .map(|a| artist_songs(lib, a as u32, 10))
            .unwrap_or_default(),
        Seed::Tracks(ids) => ids.iter().filter_map(|i| lib.index.get(i).copied()).collect(),
    };
    if seeds.is_empty() {
        return Vec::new();
    }
    let seed_artists: HashSet<u32> = seeds.iter().map(|t| lib.tracks[*t as usize].artist).collect();
    let mut scored = score(lib, taste, &seeds, &[], near, avoid, salt, first, lean);
    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    scored.truncate(RADIO_POOL);
    let mut out: Vec<u32> = Vec::with_capacity(n);
    // The song a radio starts with, in whatever version was asked for.
    let mut opener = None;
    if first && let Seed::Track(_) = seed {
        out.push(seeds[0]);
        opener = Some(lib.tracks[seeds[0] as usize].song);
    }
    let seed_cap = (n / 3).max(1);
    let mut per: HashMap<u32, usize> = HashMap::new();
    for &(t, _) in &scored {
        if out.len() >= n {
            break;
        }
        if Some(lib.tracks[t as usize].song) == opener {
            continue;
        }
        let a = lib.tracks[t as usize].artist;
        let cap = if seed_artists.contains(&a) { seed_cap } else { PER_ARTIST };
        let c = per.entry(a).or_default();
        if *c >= cap {
            continue;
        }
        *c += 1;
        out.push(t);
    }
    // A small library: fill up past the per-artist limits rather than stop short.
    for &(t, _) in &scored {
        if out.len() >= n {
            break;
        }
        if !out.contains(&t) && Some(lib.tracks[t as usize].song) != opener {
            out.push(t);
        }
    }
    let mut spaced: Vec<(u32, bool)> = out.into_iter().map(|t| (t, true)).collect();
    // The seed song stays first.
    let start = usize::from(first && matches!(seed, Seed::Track(_)));
    space_artists(lib, &mut spaced[start..], 2);
    spaced.into_iter().map(|(t, _)| t).collect()
}

/// An artist's songs to start from: favourites first, then the best known.
pub fn artist_songs(lib: &Lib, artist: u32, n: usize) -> Vec<u32> {
    let mut ts = lib.by_artist[artist as usize].clone();
    let score = |t: u32| lib.affinity(t) + KNOWN * lib.tracks[t as usize].hit;
    ts.sort_by(|x, y| score(*y).total_cmp(&score(*x)).then(x.cmp(y)));
    ts.truncate(n);
    ts
}

/// Every candidate near the seed songs with its score (unsorted), plus the
/// songs of `extra_artists` and `near`. Songs in `avoid` (in any version),
/// songs that may not go in mixes and the seeds themselves (unless `first`)
/// are left out.
#[allow(clippy::too_many_arguments)]
pub(super) fn score(
    lib: &Lib,
    taste: &Taste,
    seeds: &[u32],
    extra_artists: &[u32],
    near: &[String],
    avoid: &HashSet<String>,
    salt: u64,
    first: bool,
    lean: f32,
) -> Vec<(u32, f32)> {
    let seed_artists: HashSet<u32> = seeds.iter().map(|t| lib.tracks[*t as usize].artist).collect();
    let mut tags: HashMap<u16, f32> = HashMap::new();
    for t in seeds {
        for g in &lib.tracks[*t as usize].tags {
            *tags.entry(*g).or_default() += 1.0;
        }
    }
    let norm = tags.values().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
    let mut co: HashMap<u32, f32> = HashMap::new();
    for t in seeds {
        for (o, w) in lib.co_tracks.get(t).map(Vec::as_slice).unwrap_or(&[]) {
            *co.entry(lib.face(*o)).or_default() += w;
        }
    }
    // Artist closeness to the seed, once per artist.
    let mut artist_close: HashMap<u32, f32> = HashMap::new();
    let mut closeness = |a: u32| -> f32 {
        *artist_close
            .entry(a)
            .or_insert_with(|| seed_artists.iter().map(|s| taste.similarity(lib, a, *s)).fold(0.0f32, f32::max))
    };
    // Candidates: songs sharing a tag with the seed, by its artists, or played with it.
    let mut cand: HashSet<u32> = HashSet::new();
    for g in tags.keys() {
        cand.extend(lib.by_tag[*g as usize].iter().copied());
    }
    for a in seed_artists.iter().chain(extra_artists) {
        cand.extend(lib.by_artist[*a as usize].iter().copied());
    }
    cand.extend(co.keys().copied());
    // Closest first: the closest adds the most.
    let mut alike: HashMap<u32, f32> = HashMap::new();
    for (i, t) in near.iter().filter_map(|id| lib.index.get(id)).enumerate() {
        alike.entry(lib.face(*t)).or_insert(SOUNDS_ALIKE * (1.0 - 0.7 * i as f32 / near.len() as f32));
    }
    cand.extend(alike.keys().copied());
    let seed_songs: HashSet<u32> = seeds.iter().map(|t| lib.tracks[*t as usize].song).collect();
    let avoid = lib.songs_of(avoid);
    cand
        .into_iter()
        .filter(|t| {
            let tr = &lib.tracks[*t as usize];
            tr.eligible && taste.can_play(*t) && !avoid.contains(&tr.song) && !(seed_songs.contains(&tr.song) && !first) && lib.affinity(*t) > -1.0
        })
        .map(|t| {
            let tr = &lib.tracks[t as usize];
            let shared: f32 = tr.tags.iter().map(|g| tags.get(g).copied().unwrap_or(0.0)).sum::<f32>()
                / (norm * (tr.tags.len() as f32).sqrt().max(1.0));
            let close = closeness(tr.artist);
            let together = (co.get(&t).copied().unwrap_or(0.0) / 2.0).min(1.0);
            let known = if lib.familiar(t) { lean } else { 0.5 * KNOWN * tr.hit };
            let alike = alike.get(&t).copied().unwrap_or(0.0);
            (t, 0.45 * shared + 0.35 * close + 0.25 * together + alike + known - taste.tired(t) + 0.3 * jitter(salt, t))
        })
        .collect()
}

/// Most seed songs "Songs that fit" reads from a playlist.
pub const FITS_SEEDS: usize = 40;
/// Most songs by one artist among "Songs that fit".
const FITS_PER_ARTIST: usize = 2;

/// The playlist songs "Songs that fit" starts from: the newest additions
/// (where a playlist is heading) and an even spread of the rest.
pub fn fits_seeds(playlist: &[String]) -> Vec<String> {
    if playlist.len() <= FITS_SEEDS {
        return playlist.to_vec();
    }
    let newest = FITS_SEEDS * 5 / 8;
    let (rest, tail) = playlist.split_at(playlist.len() - newest);
    let spread = FITS_SEEDS - newest;
    let mut out: Vec<String> = (0..spread).map(|i| rest[i * rest.len() / spread].clone()).collect();
    out.extend(tail.iter().cloned());
    out
}

/// "Songs that fit" for a playlist: library songs in its style that it
/// doesn't have (in any version), its own artists included, best first, a
/// couple per artist while there are others. `avoid`: the playlist's songs
/// and any already shown.
pub fn fits(lib: &Lib, taste: &Taste, seed_ids: &[String], avoid: &HashSet<String>, n: usize, salt: u64) -> Vec<u32> {
    let seeds: Vec<u32> = seed_ids.iter().filter_map(|i| lib.index.get(i).copied()).collect();
    if seeds.is_empty() || n == 0 {
        return Vec::new();
    }
    let own: HashSet<u32> = seeds.iter().map(|t| lib.tracks[*t as usize].artist).collect();
    let mut near: Vec<u32> = own.iter().flat_map(|a| taste.similar_to(*a).iter().copied()).collect();
    near.sort_unstable();
    near.dedup();
    let mut scored = score(lib, taste, &seeds, &near, &[], avoid, salt, false, LEAN_PLAIN);
    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    scored.truncate(RADIO_POOL.max(n * 2));
    let mut out: Vec<u32> = Vec::with_capacity(n);
    let mut songs: HashSet<u32> = HashSet::new();
    let mut per: HashMap<u32, usize> = HashMap::new();
    for &(t, _) in &scored {
        if out.len() >= n {
            break;
        }
        let tr = &lib.tracks[t as usize];
        let c = per.entry(tr.artist).or_default();
        if *c < FITS_PER_ARTIST && songs.insert(tr.song) {
            *c += 1;
            out.push(t);
        }
    }
    for &(t, _) in &scored {
        if out.len() >= n {
            break;
        }
        if songs.insert(lib.tracks[t as usize].song) {
            out.push(t);
        }
    }
    let mut spaced: Vec<(u32, bool)> = out.into_iter().map(|t| (t, true)).collect();
    space_artists(lib, &mut spaced, 2);
    spaced.into_iter().map(|(t, _)| t).collect()
}

/// Smart shuffle suggestions for a playlist: songs in its style by artists
/// that aren't in it (`avoid_artists`, by artist id), not in `avoid`, and
/// songs that aren't liked before liked ones. An artist comes up at most a
/// few times while there are others to pick.
pub fn suggestions(
    lib: &Lib,
    taste: &Taste,
    seed_ids: &[String],
    avoid: &HashSet<String>,
    avoid_artists: &HashSet<String>,
    n: usize,
    salt: u64,
) -> Vec<u32> {
    let seeds: Vec<u32> = seed_ids.iter().filter_map(|i| lib.index.get(i).copied()).collect();
    if seeds.is_empty() || n == 0 {
        return Vec::new();
    }
    let own: HashSet<u32> = seeds.iter().map(|t| lib.tracks[*t as usize].artist).collect();
    // Plex's similar artists bring their songs in even without shared tags.
    let mut near: Vec<u32> = own.iter().flat_map(|a| taste.similar_to(*a).iter().copied()).collect();
    near.sort_unstable();
    near.dedup();
    let mut scored: Vec<(u32, f32)> = score(lib, taste, &seeds, &near, &[], avoid, salt, false, LEAN_NEW)
        .into_iter()
        .filter(|(t, _)| {
            let a = lib.tracks[*t as usize].artist;
            !own.contains(&a) && !avoid_artists.contains(&lib.artists[a as usize].id)
        })
        .collect();
    // Not liked first, best first within each.
    scored.sort_by(|a, b| {
        let la = lib.tracks[a.0 as usize].liked;
        let lb = lib.tracks[b.0 as usize].liked;
        la.cmp(&lb).then(b.1.total_cmp(&a.1)).then(a.0.cmp(&b.0))
    });
    scored.truncate(RADIO_POOL.max(n * 2));
    let mut out: Vec<u32> = Vec::with_capacity(n);
    let mut per: HashMap<u32, usize> = HashMap::new();
    for &(t, _) in &scored {
        if out.len() >= n {
            break;
        }
        let c = per.entry(lib.tracks[t as usize].artist).or_default();
        if *c < PER_ARTIST {
            *c += 1;
            out.push(t);
        }
    }
    // A small library: past the per-artist limit rather than stop short.
    for &(t, _) in &scored {
        if out.len() >= n {
            break;
        }
        if !out.contains(&t) {
            out.push(t);
        }
    }
    let mut spaced: Vec<(u32, bool)> = out.into_iter().map(|t| (t, true)).collect();
    space_artists(lib, &mut spaced, 2);
    spaced.into_iter().map(|(t, _)| t).collect()
}
