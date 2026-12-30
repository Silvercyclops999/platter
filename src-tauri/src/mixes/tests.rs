//! Mix engine tests on fixtures, the service against a temporary cache, and
//! a 100k-song benchmark (ignored; run it explicitly).

use std::collections::{HashMap, HashSet};

use super::engine::{self, Ctx, Generated, Taste};
use super::library::{ArtistRow, Lib, Raw, RawAlbum, RawTrack, TagKind};
use super::radio::{self, Seed};
use super::*;
use super::service::now_ms;

/// 2026-10-14 12:00 UTC, a Wednesday.
const NOW: i64 = 1_791_979_200_000;
const DAY: i64 = 24 * 3600 * 1000;
const HOUR: i64 = 3600 * 1000;

/// Twelve artists in three genres (Rock, Jazz, Hip-Hop), two albums of ten
/// songs each. Artists 0 and 1 of each genre are played a lot (their first
/// eight songs of each album), and rock and jazz sit in separate sessions.
fn raw() -> Raw {
    let genres = ["Rock", "Jazz", "Hip-Hop"];
    let mut raw = Raw::default();
    for (g, genre) in genres.iter().enumerate() {
        for a in 0..4 {
            let artist = format!("{}{a}", genre[..1].to_lowercase());
            raw.artists.push(ArtistRow { id: artist.clone(), title: format!("Artist {artist}"), thumb: Some(format!("/thumb/{artist}")), similar: vec![] });
            for al in 0..2 {
                let album = format!("{artist}-al{al}");
                let mut tags = vec![(TagKind::Genre, genre.to_string())];
                if g == 2 {
                    tags.push((TagKind::Mood, "Night".to_string()));
                }
                raw.albums.push(RawAlbum { id: album.clone(), artist_id: artist.clone(), thumb: Some(format!("/cover/{album}")), added_at: 1_000, tags, unreleased: false });
                for t in 0..10 {
                    let id = format!("{album}-t{t}");
                    let played = a < 2 && t < 8;
                    raw.tracks.push(RawTrack {
                        id: id.clone(),
                        artist_id: artist.clone(),
                        album_id: album.clone(),
                        track_number: t + 1,
                        duration_ms: 200_000,
                        tags: vec![],
                        view_count: if played { 5 } else { 0 },
                        last_viewed_at: played.then_some((NOW - 2 * DAY) / 1000),
                        ..Default::default()
                    });
                }
            }
        }
    }
    // Sessions: rock songs together at 9:00, jazz together at 21:00.
    for d in 1..20i64 {
        for (genre, hour) in [("r", 9), ("j", 21)] {
            for k in 0..6i64 {
                let a = k % 2;
                let id = format!("{genre}{a}-al0-t{}", k % 8);
                raw.listens.push((id, NOW - d * DAY + (hour - 12) * HOUR + k * 4 * 60_000, false));
            }
        }
    }
    raw
}

fn opts() -> MixOptions {
    MixOptions::default()
}

fn lib_of(raw: Raw, o: &MixOptions) -> Lib {
    Lib::build(raw, o, 10.0)
}

fn ctx() -> Ctx {
    Ctx { now_ms: NOW, tz_offset_min: 0, variety: Variety::Balanced, seed: 7, daylist_hours: 3 }
}

fn artist_of(lib: &Lib, t: u32) -> &str {
    &lib.artists[lib.tracks[t as usize].artist as usize].id
}

fn max_run(lib: &Lib, g: &Generated) -> usize {
    let (mut best, mut run) = (0, 0);
    for (i, (t, _)) in g.tracks.iter().enumerate() {
        run = if i > 0 && artist_of(lib, g.tracks[i - 1].0) == artist_of(lib, *t) { run + 1 } else { 1 };
        best = best.max(run);
    }
    best
}

#[test]
fn days_start_at_4am_local_and_weekdays_count_from_monday() {
    assert_eq!(engine::day_string(NOW), "2026-10-14");
    let c = ctx();
    assert_eq!(c.mix_day(), "2026-10-14");
    assert_eq!(c.weekday(NOW), 2, "a Wednesday");
    let early = Ctx { now_ms: NOW - 9 * HOUR, ..ctx() }; // 03:00
    assert_eq!(early.mix_day(), "2026-10-13", "before 4 am is still yesterday's mixes");
    // UTC+10: 22:00 local, same day; UTC-13: 23:00 the day before.
    assert_eq!(Ctx { tz_offset_min: 600, ..ctx() }.hour(NOW), 22);
    assert_eq!(Ctx { tz_offset_min: -13 * 60, ..ctx() }.mix_day(), "2026-10-13");
    assert_eq!(engine::day_string(0), "1970-01-01");
    assert_eq!(engine::day_string(951_782_400_000), "2000-02-29");
}

#[test]
fn top_artists_cluster_by_shared_tags_and_listening() {
    let lib = lib_of(raw(), &opts());
    let taste = Taste::new(&lib);
    let groups = engine::clusters(&lib, &taste);
    let names: Vec<HashSet<String>> =
        groups.iter().map(|g| g.iter().map(|a| lib.artists[*a as usize].id.clone()).collect()).collect();
    let together = |a: &str, b: &str| names.iter().any(|g| g.contains(a) && g.contains(b));
    assert!(together("r0", "r1"), "{names:?}");
    assert!(together("j0", "j1"), "{names:?}");
    assert!(!together("r0", "j0"), "{names:?}");
    assert!(groups.len() <= engine::DAILY_MAX);
}

#[test]
fn daily_mixes_are_mostly_favourites_with_some_fresh_songs() {
    let lib = lib_of(raw(), &opts());
    let mixes = engine::daily_mixes(&lib, &Taste::new(&lib), &ctx(), &HashSet::new());
    assert!(!mixes.is_empty());
    let m = &mixes[0];
    assert_eq!(m.title, "Daily Mix 1");
    let fav = m.tracks.iter().filter(|(_, f)| *f).count();
    let fresh = m.tracks.len() - fav;
    assert!(fav > 0 && fresh > 0, "{fav} favourites, {fresh} fresh");
    for (t, f) in &m.tracks {
        assert_eq!(*f, lib.familiar(*t), "favourites are played songs");
    }
    // Plenty of each: the split follows the setting (70/30 of 50 when balanced).
    let mut big = raw();
    for t in big.tracks.iter_mut() {
        if t.artist_id.starts_with('r') && t.view_count == 0 && t.track_number % 2 == 0 {
            t.view_count = 4;
        }
    }
    for i in 0..60 {
        big.tracks.push(RawTrack { id: format!("rx{i}"), artist_id: "r2".into(), album_id: "r2-al0".into(), duration_ms: 200_000, ..Default::default() });
        big.tracks.push(RawTrack { id: format!("ry{i}"), artist_id: "r0".into(), album_id: "r0-al1".into(), view_count: 6, duration_ms: 200_000, ..Default::default() });
    }
    let lib = lib_of(big, &opts());
    let taste = Taste::new(&lib);
    for (variety, want) in [(Variety::Balanced, 35), (Variety::Familiar, 43), (Variety::Adventurous, 25)] {
        let c = Ctx { variety, ..ctx() };
        let rock = engine::daily_mixes(&lib, &taste, &c, &HashSet::new())
            .into_iter()
            .find(|m| m.artist_ids.iter().any(|a| a == "r0"))
            .unwrap();
        assert_eq!(rock.tracks.len(), engine::DAILY_LEN);
        let fav = rock.tracks.iter().filter(|(_, f)| *f).count();
        assert_eq!(fav, want, "{variety:?}");
    }
}

#[test]
fn no_artist_plays_more_than_twice_in_a_row() {
    let lib = lib_of(raw(), &opts());
    // All-Time Top Songs is a ranking, so it keeps its order.
    for m in engine::generate_all(&lib, &ctx()).into_iter().filter(|m| m.kind != MixKind::TopSongs) {
        assert!(max_run(&lib, &m) <= 2, "{} has a run of {}", m.title, max_run(&lib, &m));
    }
    // The spacing pass itself.
    let mut list: Vec<(u32, bool)> = vec![0, 1, 2, 3, 20, 21].into_iter().map(|t| (t, true)).collect();
    engine::space_artists(&lib, &mut list, 2);
    let artists: Vec<&str> = list.iter().map(|(t, _)| artist_of(&lib, *t)).collect();
    assert_eq!(artists, vec!["r0", "r0", "r1", "r0", "r0", "r1"]);
}

#[test]
fn a_song_is_in_one_daily_mix_a_day_at_most() {
    let lib = lib_of(raw(), &opts());
    let mixes = engine::daily_mixes(&lib, &Taste::new(&lib), &ctx(), &HashSet::new());
    assert!(mixes.len() >= 2);
    let mut seen = HashSet::new();
    for m in &mixes {
        for (t, _) in &m.tracks {
            assert!(seen.insert(*t), "{} is in two Daily Mixes", lib.tracks[*t as usize].id);
        }
    }
    // A refresh keeps clear of the others.
    let others: HashSet<u32> = mixes[1..].iter().flat_map(|m| m.tracks.iter().map(|(t, _)| *t)).collect();
    let again = engine::regenerate_one(&lib, &Ctx { seed: 99, ..ctx() }, "daily:1", &others, &mixes[0].artist_ids).unwrap();
    assert!(again.tracks.iter().all(|(t, _)| !others.contains(t)));
}

#[test]
fn a_refreshed_daily_mix_comes_from_the_group_it_was_made_from() {
    let lib = lib_of(raw(), &opts());
    let id = |a: usize| lib.artists[a].id.clone();
    // Three groups; the second was too small, so Daily Mix 2 came from the third.
    let groups = vec![vec![0u32], vec![1], vec![2, 3]];
    assert_eq!(engine::daily_group(&lib, &groups, 2, &[id(2), id(3)]), Some(2));
    assert_eq!(engine::daily_group(&lib, &groups, 2, &[id(3)]), Some(2));
    // Most shared artists wins; nothing to go by: the n-th group.
    assert_eq!(engine::daily_group(&lib, &groups, 1, &[id(1), id(2), id(3)]), Some(2));
    assert_eq!(engine::daily_group(&lib, &groups, 2, &[]), Some(1));
    assert_eq!(engine::daily_group(&lib, &groups, 9, &[]), None);
}

#[test]
fn quick_skips_count_against_a_song() {
    let mut r = raw();
    for _ in 0..4 {
        r.listens.push(("r0-al0-t0".into(), NOW - HOUR, true));
        r.listens.push(("r2-al0-t0".into(), NOW - HOUR, true));
    }
    let lib = lib_of(r, &opts());
    let skipped = lib.index["r0-al0-t0"];
    let kept = lib.index["r0-al0-t2"];
    assert!(lib.affinity(skipped) < lib.affinity(kept));
    assert_eq!(lib.tracks[skipped as usize].skips, 4);
    assert_eq!(lib.tracks[skipped as usize].plays, lib.tracks[kept as usize].plays, "a skip is not a play");
    // A never played song skipped away isn't offered as something new.
    let fresh_skipped = lib.index["r2-al0-t0"];
    assert!(!lib.fresh(fresh_skipped));
    for m in engine::generate_all(&lib, &ctx()) {
        assert!(m.tracks.iter().all(|(t, _)| *t != fresh_skipped), "{}", m.title);
    }
}

#[test]
fn discover_on_repeat_and_rediscover_keep_to_their_windows() {
    let mut r = raw();
    // Played a lot 7 months ago and not since.
    for t in r.tracks.iter_mut().filter(|t| t.id.starts_with("h3-") || t.id.starts_with("h2-")) {
        t.view_count = 6;
        t.last_viewed_at = Some((NOW - 210 * DAY) / 1000);
    }
    // Old plays of a song outside the On Repeat window.
    for k in 0..5 {
        r.listens.push(("h2-al0-t0".into(), NOW - 40 * DAY - k * HOUR, false));
    }
    let lib = lib_of(r, &opts());
    let taste = Taste::new(&lib);
    let c = ctx();
    let d = engine::discover(&lib, &taste, &c).unwrap();
    assert!(d.tracks.len() <= engine::SHORT_LEN);
    assert!(d.tracks.iter().all(|(t, _)| lib.tracks[*t as usize].plays == 0), "only songs never played");
    let per_artist = d.tracks.iter().fold(HashMap::new(), |mut m: HashMap<&str, usize>, (t, _)| {
        *m.entry(artist_of(&lib, *t)).or_default() += 1;
        m
    });
    assert!(per_artist.values().all(|n| *n <= 2));
    let on = engine::on_repeat(&lib, &c).unwrap();
    let since = NOW - 30 * DAY;
    for (t, _) in &on.tracks {
        let recent = lib.plays.iter().filter(|e| e.track == *t && !e.skipped && e.at_ms >= since).count();
        assert!(recent >= 2);
    }
    assert!(on.tracks.iter().all(|(t, _)| lib.tracks[*t as usize].id != "h2-al0-t0"));
    let re = engine::rediscover(&lib, &c).unwrap();
    assert!(re.tracks.iter().all(|(t, _)| matches!(artist_of(&lib, *t), "h2" | "h3")), "only the long-unplayed songs");
    assert!(re.tracks.iter().all(|(t, _)| lib.tracks[*t as usize].id != "h2-al0-t0"), "played 40 days ago");
}

#[test]
fn new_in_your_library_takes_the_latest_albums() {
    let mut r = raw();
    for a in r.albums.iter_mut().filter(|a| a.id.starts_with("j3")) {
        a.added_at = (NOW - 2 * DAY) / 1000;
    }
    let lib = lib_of(r, &opts());
    let m = engine::new_in_library(&lib, &ctx()).unwrap();
    assert_eq!(m.tracks.len(), 6, "three songs from each of the two new albums");
    assert!(m.tracks.iter().all(|(t, _)| artist_of(&lib, *t) == "j3"));
    assert!(engine::new_in_library(&lib_of(raw(), &opts()), &ctx()).is_none(), "nothing new, no mix");
}

#[test]
fn tags_with_enough_songs_get_genre_and_mood_mixes() {
    let lib = lib_of(raw(), &opts());
    let (genres, moods) = engine::tag_mixes(&lib, &ctx());
    let titles: Vec<&str> = genres.iter().map(|m| m.title.as_str()).collect();
    assert!(titles.contains(&"Rock Mix") && titles.contains(&"Jazz Mix") && titles.contains(&"Hip-Hop Mix"), "{titles:?}");
    assert_eq!(moods.len(), 1);
    assert_eq!(moods[0].title, "Night Mix");
    assert_eq!(moods[0].kind, MixKind::Mood);
    assert!(moods[0].tracks.iter().all(|(t, _)| artist_of(&lib, *t).starts_with('h')));
    // Under 25 songs: no mix.
    let mut r = raw();
    r.albums.push(RawAlbum { id: "x".into(), artist_id: "r0".into(), tags: vec![(TagKind::Genre, "Polka".into())], ..Default::default() });
    for i in 0..24 {
        r.tracks.push(RawTrack { id: format!("x{i}"), artist_id: "r0".into(), album_id: "x".into(), ..Default::default() });
    }
    let (genres, _) = engine::tag_mixes(&lib_of(r, &opts()), &ctx());
    assert!(!genres.iter().any(|m| m.title == "Polka Mix"));
}

#[test]
fn the_daylist_follows_the_hour_and_names_the_part_of_the_day() {
    let lib = lib_of(raw(), &opts());
    // 21:30 local: the jazz played around 21:00 leads.
    let evening = Ctx { now_ms: NOW + 9 * HOUR + 30 * 60_000, ..ctx() };
    let d = engine::daylist(&lib, &evening).unwrap();
    assert_eq!(d.title, "jazz wednesday night");
    assert_eq!(d.description, "Here's some jazz, inspired by your listening on Wednesdays at night.");
    assert_eq!(d.tracks.len(), engine::DAYLIST_LEN.min(d.tracks.len()));
    let fav: Vec<u32> = d.tracks.iter().filter(|(_, f)| *f).map(|(t, _)| *t).collect();
    assert!(!fav.is_empty() && fav.iter().all(|t| artist_of(&lib, *t).starts_with('j')));
    // 9:00 local the same day: rock. The same moment in UTC+12 is 21:00 there.
    let morning = Ctx { now_ms: NOW - 3 * HOUR, ..ctx() };
    assert_eq!(engine::daylist(&lib, &morning).unwrap().title, "rock wednesday morning");
    let tz = Ctx { now_ms: NOW - 3 * HOUR, tz_offset_min: 12 * 60, ..ctx() };
    assert_eq!(engine::daylist(&lib, &tz).unwrap().title, "rock wednesday night", "plays are placed by local hour too");
    // 21:30 with 3-hour blocks: the next one starts at midnight local.
    assert_eq!(evening.next_daylist_update(), NOW + 12 * HOUR);
    assert_eq!(Ctx { daylist_hours: 1, ..evening.clone() }.next_daylist_update(), NOW + 10 * HOUR);
    assert_eq!(Ctx { tz_offset_min: 60, ..morning.clone() }.next_daylist_update(), NOW - HOUR, "10:00 local, next block at 12:00 local");
    assert_eq!(engine::part_of_day(2), "late night");
    assert_ne!(evening.daylist_slot(), morning.daylist_slot());
    let soon = Ctx { now_ms: evening.now_ms + 20 * 60_000, ..evening.clone() };
    assert_eq!(evening.daylist_slot(), soon.daylist_slot(), "same block of hours, same daylist");
}

#[test]
fn radio_refills_without_repeating_and_starts_with_its_song() {
    let lib = lib_of(raw(), &opts());
    let taste = Taste::new(&lib);
    let seed = Seed::Track("r0-al0-t0".into());
    let first = radio::batch(&lib, &taste, &seed, &[], &HashSet::new(), radio::RADIO_BATCH, 1, true, radio::LEAN_PLAIN);
    assert_eq!(lib.tracks[first[0] as usize].id, "r0-al0-t0");
    assert_eq!(first.len(), radio::RADIO_BATCH);
    let rock = first.iter().filter(|t| artist_of(&lib, **t).starts_with('r')).count();
    assert!(rock * 2 > first.len(), "mostly like the seed: {rock} of {}", first.len());
    let mut avoid: HashSet<String> = first.iter().map(|t| lib.tracks[*t as usize].id.clone()).collect();
    let next = radio::batch(&lib, &taste, &seed, &[], &avoid, radio::RADIO_BATCH, 2, false, radio::LEAN_PLAIN);
    assert!(!next.is_empty());
    for t in &next {
        assert!(avoid.insert(lib.tracks[*t as usize].id.clone()), "repeated {}", lib.tracks[*t as usize].id);
    }
    let seed_artist = next.iter().filter(|t| artist_of(&lib, **t) == "r0").count();
    assert!(seed_artist <= radio::RADIO_BATCH / 3);
    // Artist radio and similar music after a context.
    assert!(!radio::batch(&lib, &taste, &Seed::Artist("j1".into()), &[], &HashSet::new(), 10, 3, true, radio::LEAN_PLAIN).is_empty());
    let after = radio::batch(&lib, &taste, &Seed::Tracks(vec!["h0-al0-t0".into()]), &[], &HashSet::new(), 10, 4, false, radio::LEAN_PLAIN);
    assert!(after.iter().all(|t| lib.tracks[*t as usize].id != "h0-al0-t0"));
    assert_eq!(Seed::parse("artist:5"), Some(Seed::Artist("5".into())));
    assert_eq!(Seed::parse("album:5"), None);
}

#[test]
fn smart_shuffle_suggests_other_artists_in_the_playlists_style() {
    let mut r = raw();
    // r2's songs are liked: they come after songs that aren't.
    for t in r.tracks.iter_mut().filter(|t| t.artist_id == "r2") {
        t.rating = Some(10.0);
    }
    // r3 is listed as similar to r0 by Plex.
    r.artists.iter_mut().find(|a| a.id == "r0").unwrap().similar = vec!["Artist r3".into()];
    let lib = lib_of(r, &opts());
    let taste = Taste::new(&lib);
    let playlist: Vec<String> = (0..6).map(|t| format!("r0-al0-t{t}")).collect();
    let avoid: HashSet<String> = playlist.iter().cloned().collect();
    let artists: HashSet<String> = ["r0".to_string()].into();
    let picks = radio::suggestions(&lib, &taste, &playlist, &avoid, &artists, 6, 1);
    assert_eq!(picks.len(), 6);
    let ids: Vec<&str> = picks.iter().map(|t| lib.tracks[*t as usize].id.as_str()).collect();
    assert!(ids.iter().all(|id| !id.starts_with("r0-")), "no songs by the playlist's own artist: {ids:?}");
    assert!(ids.iter().all(|id| !avoid.contains(*id)));
    let rock = ids.iter().filter(|id| id.starts_with('r')).count();
    assert!(rock * 2 > ids.len(), "mostly in the playlist's style: {ids:?}");
    assert!(ids.iter().all(|id| !id.starts_with("r2-")), "not-liked songs first: {ids:?}");
    let mut per: HashMap<&str, usize> = HashMap::new();
    for t in &picks {
        *per.entry(artist_of(&lib, *t)).or_default() += 1;
    }
    assert!(per.values().all(|n| *n <= 3), "a few per artist: {per:?}");
    // Each rebuild picks a fresh set.
    let again = radio::suggestions(&lib, &taste, &playlist, &avoid, &artists, 6, 99);
    assert_ne!(again, picks);
    // Hidden artists and the unreleased setting keep songs out.
    let mut hidden = crate::hidden::HiddenSet::default();
    hidden.artists.insert("r1".into());
    let mut r = raw();
    r.albums.iter_mut().find(|a| a.id == "r3-al0").unwrap().unreleased = true;
    let o = MixOptions { hidden: std::sync::Arc::new(hidden), include_unreleased: false, ..opts() };
    let lib = lib_of(r, &o);
    let taste = Taste::new(&lib);
    for t in radio::suggestions(&lib, &taste, &playlist, &avoid, &artists, 40, 2) {
        let id = &lib.tracks[t as usize].id;
        assert!(!id.starts_with("r1-") && !id.starts_with("r3-al0") && !id.starts_with("r0-"), "{id}");
    }
}

#[test]
fn hidden_songs_and_artists_stay_out_of_mixes_and_radio() {
    let mut hidden = crate::hidden::HiddenSet::default();
    hidden.artists.insert("r1".into());
    hidden.tracks.insert("r0-al0-t3".into());
    let o = MixOptions { hidden: std::sync::Arc::new(hidden), ..opts() };
    let lib = lib_of(raw(), &o);
    let banned = |id: &str| id.starts_with("r1-") || id == "r0-al0-t3";
    for t in &lib.tracks {
        assert_eq!(t.eligible, !banned(&t.id), "{}", t.id);
    }
    // Radio and "keep playing similar music" (a radio of the last songs).
    let taste = Taste::new(&lib);
    for seed in [Seed::Track("r0-al0-t0".into()), Seed::Artist("r0".into()), Seed::Tracks(vec!["r0-al0-t0".into()])] {
        let b = radio::batch(&lib, &taste, &seed, &[], &HashSet::new(), 40, 5, true, radio::LEAN_PLAIN);
        assert!(!b.is_empty());
        assert!(b.iter().all(|t| !banned(&lib.tracks[*t as usize].id)));
    }
    // Hiding doesn't change the fingerprint (no remaking every mix).
    assert_eq!(o.fingerprint(), opts().fingerprint());
}

#[tokio::test]
async fn a_song_hidden_after_a_mix_was_made_leaves_its_page() {
    let (s, _db, _d) = service();
    s.ensure_fresh_blocking(NOW).unwrap();
    let ids = crate::hidden::HiddenIds::default();
    s.set_hidden_ids(ids.clone());
    let before = s.page("daily:1".into(), None).await.unwrap();
    let gone = before.tracks[0].id.clone();
    let mut h = crate::hidden::HiddenSet { version: 1, ..Default::default() };
    h.tracks.insert(gone.clone());
    ids.set(h);
    let after = s.page("daily:1".into(), None).await.unwrap();
    assert_eq!(after.tracks.len() + 1, before.tracks.len());
    assert_eq!(after.familiar.len(), after.tracks.len());
    assert!(after.tracks.iter().all(|t| t.id != gone));
    assert_eq!(after.mix.track_count as usize, after.tracks.len());
    // Mixes made from now on leave it out too.
    let lib = s.lib().unwrap();
    assert!(!lib.tracks[lib.index[&gone] as usize].eligible);
}

#[test]
fn exclusions_and_filters_keep_songs_out() {
    let mut r = raw();
    r.tracks.iter_mut().find(|t| t.id == "r0-al0-t1").unwrap().explicit = true;
    r.tracks.iter_mut().find(|t| t.id == "r0-al0-t2").unwrap().edit = true;
    r.albums.iter_mut().find(|a| a.id == "r1-al0").unwrap().unreleased = true;
    let o = MixOptions {
        exclude_artists: vec!["j0".into()],
        exclude_albums: vec!["r0-al1".into()],
        exclude_genres: vec!["hip-hop".into()],
        include_unreleased: false,
        tag_view: crate::tags::TagView { filter_explicit: true, show_edits: false, group_editions: true },
        ..opts()
    };
    let lib = lib_of(r, &o);
    let banned = |id: &str| {
        id.starts_with("j0-") || id.starts_with("r0-al1") || id.starts_with('h') || id.starts_with("r1-al0") || id == "r0-al0-t1" || id == "r0-al0-t2"
    };
    let all = engine::generate_all(&lib, &ctx());
    assert!(!all.is_empty());
    for m in &all {
        for (t, _) in &m.tracks {
            assert!(!banned(&lib.tracks[*t as usize].id), "{} has {}", m.title, lib.tracks[*t as usize].id);
        }
    }
    let taste = Taste::new(&lib);
    for t in radio::batch(&lib, &taste, &Seed::Track("r0-al0-t0".into()), &[], &HashSet::new(), 20, 5, true, radio::LEAN_PLAIN) {
        assert!(!banned(&lib.tracks[t as usize].id));
    }
    // Shown again when allowed.
    let lib = lib_of(raw(), &opts());
    assert!(lib.tracks.iter().all(|t| t.eligible));
}

#[test]
fn plex_history_counts_but_not_twice_for_a_reported_play() {
    let mut r = raw();
    r.listens.push(("j3-al0-t0".into(), NOW - HOUR, false));
    r.history.push(("j3-al0-t0".into(), NOW - HOUR + 60_000));
    r.history.push(("j3-al0-t0".into(), NOW - 5 * DAY));
    let lib = lib_of(r, &opts());
    assert_eq!(lib.tracks[lib.index["j3-al0-t0"] as usize].plays, 2);
}

#[test]
fn all_time_top_songs_rank_by_plays() {
    let mut r = raw();
    r.tracks.iter_mut().find(|t| t.id == "j3-al1-t9").unwrap().view_count = 50;
    let lib = lib_of(r, &opts());
    let top = engine::top_songs(&lib).unwrap();
    assert_eq!(lib.tracks[top.tracks[0].0 as usize].id, "j3-al1-t9");
    let plays: Vec<u32> = top.tracks.iter().map(|(t, _)| lib.tracks[*t as usize].plays).collect();
    assert!(plays.windows(2).all(|w| w[0] >= w[1]));
    assert!(plays.iter().all(|p| *p > 0));
    assert!(top.tracks.len() <= engine::TOP_SONGS_LEN);
}

#[test]
fn the_same_day_gives_the_same_mixes() {
    let lib = lib_of(raw(), &opts());
    assert_eq!(engine::generate_all(&lib, &ctx()), engine::generate_all(&lib, &ctx()));
}

// ------------------------------------------------------------------ cache

pub(crate) fn fill_db(db: &crate::db::DbHandle, raw: &Raw) {
    db.write(|c| {
        let tx = c.transaction()?;
        {
            let mut ar = tx.prepare("INSERT INTO artists (id, title, sort_title, thumb) VALUES (?1, ?2, ?2, ?3)")?;
            for a in &raw.artists {
                ar.execute(rusqlite::params![a.id, a.title, a.thumb])?;
            }
            let mut al = tx.prepare(
                "INSERT INTO albums (id, title, sort_title, artist_id, artist_title, thumb, added_at, genres, moods)
                 VALUES (?1, ?1, ?1, ?2, '', ?3, ?4, ?5, ?6)",
            )?;
            for a in &raw.albums {
                let pick = |k: TagKind| serde_json::to_string(&a.tags.iter().filter(|t| t.0 == k).map(|t| &t.1).collect::<Vec<_>>()).unwrap();
                al.execute(rusqlite::params![a.id, a.artist_id, a.thumb, a.added_at, pick(TagKind::Genre), pick(TagKind::Mood)])?;
            }
            let mut tr = tx.prepare(
                "INSERT INTO tracks (id, title, album_id, album_title, artist_id, artist_title, track_number, duration_ms,
                   part_key, view_count, last_viewed_at, thumb)
                 VALUES (?1, coalesce(nullif(?8, ''), ?1), ?2, ?2, ?3, '', ?4, ?5, '/p/' || ?1, ?6, ?7, '/cover/' || ?2)",
            )?;
            for t in &raw.tracks {
                tr.execute(rusqlite::params![t.id, t.album_id, t.artist_id, t.track_number, t.duration_ms as i64, t.view_count, t.last_viewed_at, t.title])?;
            }
            let mut ll = tx.prepare("INSERT INTO listen_log (rating_key, started_at, skipped, completed) VALUES (?1, ?2, ?3, 1)")?;
            for (id, at, skipped) in &raw.listens {
                ll.execute(rusqlite::params![id, at, skipped])?;
            }
        }
        tx.commit()?;
        Ok(())
    })
    .unwrap();
}

fn service() -> (MixService, crate::db::DbHandle, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = crate::db::DbHandle::open(dir.path().join("m.db")).unwrap();
    fill_db(&db, &raw());
    (MixService::new(db.clone()), db, dir)
}

fn stored_day(db: &crate::db::DbHandle) -> Option<String> {
    db.read(|c| store::get_kv(c, store::KEY_DAY)).unwrap()
}

#[test]
fn mixes_are_made_once_a_day_and_the_daylist_by_its_block_of_hours() {
    let (s, db, _d) = service();
    assert!(s.ensure_fresh_blocking(NOW).unwrap());
    assert_eq!(stored_day(&db).as_deref(), Some("2026-10-14"));
    let n = db.read(store::count).unwrap();
    assert!(n > 4, "{n} mixes");
    assert!(!s.ensure_fresh_blocking(NOW + 30 * 60_000).unwrap(), "nothing due yet");
    // Next daylist block: only the daylist is made again.
    let before = db.read(|c| store::tracks(c, "daily:1")).unwrap();
    assert!(s.ensure_fresh_blocking(NOW + 3 * HOUR).unwrap());
    assert_eq!(db.read(|c| store::tracks(c, "daily:1")).unwrap(), before);
    assert_eq!(stored_day(&db).as_deref(), Some("2026-10-14"));
    // After 4 am the next day: all of them.
    assert!(s.ensure_fresh_blocking(NOW + 17 * HOUR).unwrap());
    assert_eq!(stored_day(&db).as_deref(), Some("2026-10-15"));
    // New settings: made again.
    s.set_options(MixOptions { exclude_artists: vec!["r0".into()], ..MixOptions::default() });
    assert!(s.ensure_fresh_blocking(NOW + 17 * HOUR).unwrap());
    let all = db.read(store::all).unwrap();
    assert!(all.iter().all(|(_, ts, _)| ts.iter().all(|t| t.artist_id != "r0")));
}

#[tokio::test]
async fn shelves_pages_steering_and_refresh() {
    let (s, db, _d) = service();
    s.ensure_fresh_blocking(NOW).unwrap();
    let shelves = db.read(store::all).unwrap();
    let first = &shelves[0].0;
    assert_eq!(first.id, "daily:1");
    assert_eq!(first.art.as_deref(), Some(format!("/thumb/{}", first.artist_ids[0]).as_str()), "the leading artist's photo");
    assert!(first.description.ends_with("and more"));
    assert_eq!(first.track_count as usize, shelves[0].1.len());
    let page = s.page("daily:1".into(), None).await.unwrap();
    assert_eq!(page.tracks.len(), page.familiar.len());
    let fam = |p: &MixPage| p.familiar.iter().filter(|f| **f).count();
    let more = s.page("daily:1".into(), Some(MixSteer::Familiar)).await.unwrap();
    let less = s.page("daily:1".into(), Some(MixSteer::New)).await.unwrap();
    assert!(fam(&more) >= fam(&less), "{} vs {}", fam(&more), fam(&less));
    assert_eq!(more.steer, Some(MixSteer::Familiar));
    // Steering doesn't change the stored mix.
    assert_eq!(s.page("daily:1".into(), None).await.unwrap().tracks, page.tracks);
    let shelves = s.shelves().await.unwrap();
    assert!(shelves.made_for_you.iter().any(|m| m.kind == MixKind::Daily));
    assert!(shelves.moods.iter().all(|m| m.kind == MixKind::Mood));
    assert!(shelves.genres.iter().any(|m| m.title == "Rock Mix"));
    assert!(!shelves.made_for_you.iter().any(|m| m.kind == MixKind::TopSongs), "Top Songs stays off Made for you");
    let daylist = shelves.made_for_you.iter().find(|m| m.kind == MixKind::Daylist).unwrap();
    assert!(daylist.next_update_at.is_some_and(|t| t > now_ms()));
    let radio = s.radio_page("track:r0-al0-t0".into(), None, Some(1)).await.unwrap();
    assert_eq!(radio.mix.title, "r0-al0-t0 Radio");
    assert_eq!(radio.tracks[0].id, "r0-al0-t0", "starts with its song");
    assert!(radio.mix.description.starts_with("with Artist r0, "), "{}", radio.mix.description);
    assert_eq!(radio.mix.covers.len(), 3, "the song's cover and two artists");
    assert_eq!(radio.mix.kind, MixKind::Radio);
    let fam = |p: &MixPage| p.familiar.iter().filter(|f| **f).count();
    let lean_new = s.radio_page("track:r0-al0-t0".into(), Some(MixSteer::New), Some(1)).await.unwrap();
    let lean_fam = s.radio_page("track:r0-al0-t0".into(), Some(MixSteer::Familiar), Some(1)).await.unwrap();
    assert!(fam(&lean_fam) >= fam(&lean_new));
    let artist = s.radio_page("artist:j1".into(), None, Some(1)).await.unwrap();
    assert_eq!(artist.mix.title, "Artist j1 Radio");
    assert!(s.radio_page("album:1".into(), None, Some(1)).await.is_err());
    let refreshed = s.refresh("genre:rock".into()).await.unwrap();
    assert_eq!(refreshed.mix.id, "genre:rock");
    assert!(s.page("nope".into(), None).await.is_err());
}

#[tokio::test]
async fn a_song_hidden_after_a_mix_was_made_does_not_play_from_it() {
    use crate::audio::source::{ContextKind, PlayContext, TrackLookup};
    let (s, db, _d) = service();
    let ids = crate::hidden::HiddenIds::default();
    s.set_hidden_ids(ids.clone());
    // Today's mixes (the shelves make them for the real date).
    s.shelves().await.unwrap();
    let stored = db.read(|c| store::tracks(c, "daily:1")).unwrap().0;
    let gone = stored[2].id.clone();
    let mut h = crate::hidden::HiddenSet { version: 1, ..Default::default() };
    h.tracks.insert(gone.clone());
    ids.set(h);
    // Play from the page or the card (no song list sent).
    let lookup = crate::bridge::CacheLookup(db.clone(), None, Default::default(), Some(s.clone()));
    let mix = lookup
        .context(&PlayContext { kind: ContextKind::Mix, id: Some("daily:1".into()), track_ids: None })
        .await
        .unwrap();
    assert_eq!(mix.tracks.len() + 1, stored.len());
    assert!(mix.tracks.iter().all(|t| t.id != gone));
    // The card counts what plays.
    let shelves = s.shelves().await.unwrap();
    let card = shelves.made_for_you.iter().find(|m| m.id == "daily:1").unwrap();
    assert_eq!(card.track_count as usize, mix.tracks.len());
    assert_eq!(card.duration_ms, mix.tracks.iter().map(|t| t.duration_ms).sum::<u64>());
}

#[tokio::test]
async fn mix_and_radio_contexts_resolve_through_the_cache() {
    use crate::audio::source::{ContextKind, PlayContext, TrackLookup};
    let (s, db, _d) = service();
    s.ensure_fresh_blocking(NOW).unwrap();
    let lookup = crate::bridge::CacheLookup(db.clone(), None, Default::default(), Some(s.clone()));
    let mix = lookup
        .context(&PlayContext { kind: ContextKind::Mix, id: Some("daily:1".into()), track_ids: None })
        .await
        .unwrap();
    assert_eq!(mix.title.as_deref(), Some("Daily Mix 1"));
    assert_eq!(mix.tracks, db.read(|c| store::tracks(c, "daily:1")).unwrap().0);
    let steered = lookup
        .context(&PlayContext { kind: ContextKind::Mix, id: Some("daily:1".into()), track_ids: Some(vec!["j0-al0-t0".into()]) })
        .await
        .unwrap();
    assert_eq!(steered.tracks.len(), 1);
    let r = lookup
        .context(&PlayContext { kind: ContextKind::Radio, id: Some("track:r0-al0-t0".into()), track_ids: None })
        .await
        .unwrap();
    assert_eq!(r.title.as_deref(), Some("r0-al0-t0 Radio"));
    assert_eq!(r.tracks[0].id, "r0-al0-t0");
    let ar = lookup
        .context(&PlayContext { kind: ContextKind::Radio, id: Some("artist:j1".into()), track_ids: None })
        .await
        .unwrap();
    assert_eq!(ar.title.as_deref(), Some("Artist j1 Radio"));
    let more = lookup
        .more(&crate::audio::source::MoreRequest {
            kind: ContextKind::Radio,
            id: Some("track:r0-al0-t0".into()),
            seed_ids: vec![],
            avoid: r.tracks.iter().map(|t| t.id.clone()).collect(),
            n: 10,
            smart: false,
            avoid_artists: vec![],
        })
        .await
        .unwrap();
    assert!(!more.is_empty());
    assert!(more.iter().all(|t| !r.tracks.iter().any(|o| o.id == t.id)));
}

// ------------------------------------------------------------------ benchmark

/// 100k songs, 5k artists, 10k albums, 40 genres and 30 moods, 30k plays.
pub(crate) fn big_raw() -> Raw {
    let mut raw = Raw::default();
    let mut x: u64 = 42;
    let mut rnd = move |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    for a in 0..5_000 {
        raw.artists.push(ArtistRow { id: format!("a{a}"), title: format!("Artist {a}"), thumb: None, similar: vec![] });
    }
    for al in 0..10_000u64 {
        let artist = al / 2;
        let g = artist % 40;
        let tags = vec![
            (TagKind::Genre, format!("Genre {g}")),
            (TagKind::Style, format!("Style {}", (g * 3 + rnd(3)) % 90)),
            (TagKind::Mood, format!("Mood {}", rnd(30))),
        ];
        raw.albums.push(RawAlbum { id: format!("al{al}"), artist_id: format!("a{artist}"), thumb: None, added_at: (NOW / 1000) - rnd(400) as i64 * 86_400, tags, unreleased: false });
        for t in 0..10 {
            let id = format!("t{al}-{t}");
            raw.tracks.push(RawTrack {
                id,
                artist_id: format!("a{artist}"),
                album_id: format!("al{al}"),
                track_number: t + 1,
                duration_ms: 200_000,
                view_count: if rnd(5) == 0 { rnd(20) as u32 } else { 0 },
                rating: (rnd(50) == 0).then_some(10.0),
                ..Default::default()
            });
        }
    }
    for k in 0..30_000i64 {
        let al = rnd(600);
        let id = format!("t{al}-{}", rnd(10));
        raw.listens.push((id, NOW - 200 * DAY + k * 9 * 60_000, rnd(8) == 0));
    }
    raw
}

#[tokio::test]
#[ignore = "benchmark: 100k songs; run with --ignored --nocapture"]
async fn bench_daily_regeneration_on_100k_songs() {
    let dir = tempfile::tempdir().unwrap();
    let db = crate::db::DbHandle::open(dir.path().join("big.db")).unwrap();
    fill_db(&db, &big_raw());
    let s = MixService::new(db.clone());
    let t = std::time::Instant::now();
    assert!(s.ensure_fresh_blocking(NOW).unwrap());
    let full = t.elapsed();
    let n = db.read(store::count).unwrap();
    // A radio batch on the cached snapshot.
    let t = std::time::Instant::now();
    let ids = s.radio_ids(Seed::Track("t5-0".into()), HashSet::new(), None, 20, true).await.unwrap();
    let radio = t.elapsed();
    println!("daily regeneration (load + make + store) of {n} mixes on 100k songs: {full:?}; radio batch: {radio:?}");
    assert_eq!(ids.len(), 20);
    assert!(full < std::time::Duration::from_secs(2), "took {full:?}");
}

#[test]
fn mixes_made_from_a_half_synced_library_are_made_again_once_it_fills() {
    let (s, db, _d) = service();
    assert!(s.ensure_fresh_blocking(NOW).unwrap());
    let total: i64 = db.read(|c| Ok(c.query_row("SELECT count(*) FROM tracks", [], |r| r.get(0))?)).unwrap();
    let add = |n: i64, tag: &str| {
        db.write(|c| {
            for i in 0..n {
                c.execute(
                    "INSERT INTO tracks (id, title, album_id, album_title, artist_id, artist_title, track_number, duration_ms, part_key)
                     SELECT id || ?1, title, album_id, album_title, artist_id, artist_title, track_number, duration_ms, part_key || ?1
                     FROM tracks WHERE id NOT LIKE '%+%' ORDER BY id LIMIT 1 OFFSET ?2",
                    rusqlite::params![format!("+{tag}{i}"), i % total],
                )?;
            }
            Ok(())
        })
        .unwrap();
    };
    // A few more songs the same day: the mixes stay.
    add(total / 10, "a");
    assert!(!s.ensure_fresh_blocking(NOW + 60_000).unwrap(), "a small change waits for tomorrow");
    // The sync brings in many more: made again.
    add(total / 2, "b");
    assert!(s.ensure_fresh_blocking(NOW + 120_000).unwrap());
    assert!(!s.ensure_fresh_blocking(NOW + 180_000).unwrap(), "once");
}

#[tokio::test]
async fn background_checks_wait_for_the_time_zone() {
    let (s, db, _d) = service();
    assert!(!s.ensure_fresh_in_background(NOW).await.unwrap());
    assert_eq!(db.read(store::count).unwrap(), 0, "nothing made on a guessed zone");
    s.set_tz(120);
    assert!(s.ensure_fresh_in_background(NOW).await.unwrap());
    // A restart remembers the zone.
    let again = MixService::new(db.clone());
    assert!(!again.ensure_fresh_in_background(NOW + 60_000).await.unwrap(), "nothing due, but not refused either");
    assert!(db.read(store::count).unwrap() > 0);
}

// ------------------------------------------------------------------ intros and skits

#[test]
fn intros_skits_and_snippets_look_like_filler() {
    use super::library::filler_shape;
    let s = 1000;
    for (title, ms) in [
        ("Intro", 45 * s),
        ("Skit", 190 * s),
        ("Mom's Voicemail (Skit)", 75 * s),
        ("Interlude", 120 * s),
        ("Outro (feat. Someone)", 90 * s),
        ("Prelude", 100 * s),
        ("Introduction", 80 * s),
        ("Pt. 2 - Skit", 240 * s),
        ("INTRO", 0),
        ("Song", 40 * s),
        ("Introspection", 50 * s),
    ] {
        assert!(filler_shape(title, ms, 200 * s), "{title} {ms}");
    }
    for (title, ms) in [
        ("Song", 200 * s),
        ("Song", 0),
        ("Song", 60 * s),
        ("Tune Number 9 (Interlude)", 189 * s),
        ("Intro to Love", 210 * s),
        ("Introspection", 200 * s),
        ("Skitzo Dancer", 220 * s),
        ("Interlude", 150 * s),
    ] {
        assert!(!filler_shape(title, ms, 200 * s), "{title} {ms}");
    }
    // An album of short songs keeps them, all but its skits.
    for (title, ms) in [("Song", 50 * s), ("Prelude No. 4", 110 * s), ("Intro", 40 * s)] {
        assert!(!filler_shape(title, ms, 90 * s), "{title} {ms}");
    }
    assert!(filler_shape("Skit", 40 * s, 90 * s));
}

#[test]
fn an_album_of_short_songs_stays_in_mixes() {
    let mut r = raw();
    for t in r.tracks.iter_mut().filter(|t| t.album_id == "r0-al0") {
        t.duration_ms = 50_000;
    }
    let lib = lib_of(r, &opts());
    assert!(lib.tracks.iter().all(|t| !t.filler && t.eligible));
}

/// [`raw`] with an intro, a skit and an interlude on r0's first album, all
/// played as part of the album, plus a liked skit and an intro played on its
/// own a few times on r1's album.
fn raw_with_skits() -> Raw {
    let mut r = raw();
    let add = |r: &mut Raw, id: &str, album: &str, title: &str, ms: u64, n: u32| {
        r.tracks.push(RawTrack {
            id: id.into(),
            title: title.into(),
            artist_id: album[..2].into(),
            album_id: album.into(),
            track_number: n,
            duration_ms: ms,
            view_count: 8,
            last_viewed_at: Some((NOW - 2 * DAY) / 1000),
            ..Default::default()
        });
    };
    add(&mut r, "s-intro", "r0-al0", "Intro", 40_000, 11);
    add(&mut r, "s-skit", "r0-al0", "Studio Talk (Skit)", 95_000, 12);
    add(&mut r, "s-inter", "r0-al0", "Interlude", 110_000, 13);
    add(&mut r, "s-snip", "j0-al0", "Untitled", 30_000, 11);
    add(&mut r, "s-liked", "r1-al0", "Skit", 70_000, 11);
    add(&mut r, "s-alone", "r1-al0", "Intro", 50_000, 12);
    r.tracks.last_mut().unwrap().view_count = 0;
    r.tracks.iter_mut().find(|t| t.id == "s-liked").unwrap().rating = Some(10.0);
    // Album plays: each one between two songs of its album.
    for d in 1..15i64 {
        let at = NOW - d * DAY + 3 * HOUR;
        for (k, id) in ["r0-al0-t0", "s-intro", "s-skit", "s-inter", "r0-al0-t1"].iter().enumerate() {
            r.listens.push((id.to_string(), at + k as i64 * 2 * 60_000, false));
        }
        r.listens.push(("j0-al0-t0".into(), at + 2 * HOUR, false));
        r.listens.push(("s-snip".into(), at + 2 * HOUR + 4 * 60_000, false));
    }
    // The intro on its own: a separate session each time, three days.
    for d in 1..4i64 {
        r.listens.push(("s-alone".into(), NOW - d * DAY - 5 * HOUR, false));
    }
    r
}

const FILLER: [&str; 4] = ["s-intro", "s-skit", "s-inter", "s-snip"];

#[test]
fn intros_and_skits_played_with_their_album_stay_out_of_every_mix_and_radio() {
    let lib = lib_of(raw_with_skits(), &opts());
    for id in FILLER {
        let t = &lib.tracks[lib.index[id] as usize];
        assert!(t.filler && !t.eligible, "{id}");
        assert!(t.plays >= 8, "{id} is played a lot, but only with its album");
    }
    let all = engine::generate_all(&lib, &ctx());
    assert!(all.iter().any(|m| m.kind == MixKind::Daily));
    assert!(all.iter().any(|m| m.kind == MixKind::OnRepeat));
    assert!(all.iter().any(|m| m.kind == MixKind::TopSongs));
    for m in &all {
        for (t, _) in &m.tracks {
            let id = &lib.tracks[*t as usize].id;
            assert!(!FILLER.contains(&id.as_str()), "{} has {id}", m.title);
        }
    }
    let taste = Taste::new(&lib);
    for seed in [Seed::Track("r0-al0-t0".into()), Seed::Artist("r0".into()), Seed::Tracks(vec!["r0-al0-t1".into()])] {
        for t in radio::batch(&lib, &taste, &seed, &[], &HashSet::new(), 40, 5, true, radio::LEAN_PLAIN) {
            let id = &lib.tracks[t as usize].id;
            assert!(!FILLER.contains(&id.as_str()), "radio has {id}");
        }
    }
}

#[test]
fn a_liked_skit_or_an_intro_played_on_its_own_stays_in() {
    let lib = lib_of(raw_with_skits(), &opts());
    for id in ["s-liked", "s-alone"] {
        let t = &lib.tracks[lib.index[id] as usize];
        assert!(!t.filler && t.eligible, "{id}");
    }
    // The one played on its own three times makes On Repeat like any song.
    let on_repeat = engine::on_repeat(&lib, &ctx()).unwrap();
    assert!(on_repeat.tracks.iter().any(|(t, _)| lib.tracks[*t as usize].id == "s-alone"));
    // Twice isn't enough yet.
    let mut r = raw_with_skits();
    r.listens.retain(|l| !(l.0 == "s-alone" && l.1 < NOW - 3 * DAY));
    let lib = lib_of(r, &opts());
    assert!(lib.tracks[lib.index["s-alone"] as usize].filler);
}

#[test]
fn skits_from_the_cache_are_left_out_by_title() {
    let dir = tempfile::tempdir().unwrap();
    let db = crate::db::DbHandle::open(dir.path().join("m.db")).unwrap();
    fill_db(&db, &raw_with_skits());
    let s = MixService::new(db.clone());
    s.ensure_fresh_blocking(NOW).unwrap();
    let lib = s.lib().unwrap();
    assert!(lib.tracks[lib.index["s-skit"] as usize].filler, "read the title from the cache");
    let in_mixes: HashSet<String> = db
        .read(|c| {
            let mut st = c.prepare("SELECT track_id FROM mix_tracks")?;
            let ids = st.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<_, _>>()?;
            Ok(ids)
        })
        .unwrap();
    assert!(!in_mixes.is_empty());
    for id in FILLER {
        assert!(!in_mixes.contains(id), "{id}");
    }
}

// ------------------------------------------------------- copies, hits, moods

/// [`raw`] with r2's first song also on an album of its own and as a live
/// take, in one versions group.
fn raw_with_copies() -> Raw {
    let mut raw = raw();
    let song = raw.tracks.iter_mut().find(|t| t.id == "r2-al0-t0").unwrap();
    song.group = Some("g1".into());
    song.title = "Low Tide".into();
    let base = song.clone();
    for (id, noted) in [("r2-live", true), ("r2-single", false)] {
        raw.tracks.insert(0, RawTrack { id: id.into(), album_id: "r2-al1".into(), noted, ..base.clone() });
    }
    raw
}

fn ids(lib: &Lib, ts: &[u32]) -> Vec<String> {
    ts.iter().map(|t| lib.tracks[*t as usize].id.clone()).collect()
}

fn may_play(lib: &Lib, id: &str) -> bool {
    lib.tracks[lib.index[id] as usize].eligible
}

#[test]
fn a_song_you_have_twice_goes_in_once_as_the_copy_you_play() {
    let copies = ["r2-live", "r2-single", "r2-al0-t0"];
    let picked = |raw: Raw| {
        let lib = lib_of(raw, &opts());
        copies.iter().filter(|c| may_play(&lib, c)).map(|c| c.to_string()).collect::<Vec<_>>()
    };
    assert_eq!(picked(raw_with_copies()), ["r2-single"], "the plain one over the live take");
    let set = |id: &str, f: &dyn Fn(&mut RawTrack)| {
        let mut raw = raw_with_copies();
        f(raw.tracks.iter_mut().find(|t| t.id == id).unwrap());
        raw
    };
    assert_eq!(picked(set("r2-al0-t0", &|t| t.view_count = 2)), ["r2-al0-t0"], "the one played");
    let mut liked = set("r2-live", &|t| t.rating = Some(10.0));
    liked.tracks.iter_mut().find(|t| t.id == "r2-al0-t0").unwrap().view_count = 9;
    assert_eq!(picked(liked), ["r2-live"], "a like says which");
    assert_eq!(picked(set("r2-single", &|t| t.unreleased = true)), ["r2-al0-t0"], "a released one first");
    // Every mix and every radio batch has one copy at most.
    let lib = lib_of(raw_with_copies(), &opts());
    for g in engine::generate_all(&lib, &ctx()) {
        assert!(g.tracks.iter().filter(|(t, _)| copies.contains(&lib.tracks[*t as usize].id.as_str())).count() <= 1, "{}", g.title);
    }
}

#[test]
fn radio_leaves_out_every_version_of_a_song_already_there() {
    let lib = lib_of(raw_with_copies(), &opts());
    let taste = Taste::new(&lib);
    let run = |seed: Seed, avoid: &[&str], first| {
        let avoid = avoid.iter().map(|s| s.to_string()).collect();
        ids(&lib, &radio::batch(&lib, &taste, &seed, &[], &avoid, 60, 1, first, radio::LEAN_PLAIN))
    };
    // Queued as the live take: no other copy follows.
    let after = run(Seed::Artist("r2".into()), &["r2-live"], false);
    assert!(!after.is_empty() && after.iter().all(|i| i != "r2-single" && i != "r2-al0-t0" && i != "r2-live"), "{after:?}");
    // A radio from the live take opens with it, not with the single too.
    let from = run(Seed::Track("r2-live".into()), &[], true);
    assert_eq!(from[0], "r2-live");
    assert!(from[1..].iter().all(|i| i != "r2-single" && i != "r2-al0-t0" && i != "r2-live"), "{from:?}");
}

#[test]
fn new_songs_start_with_the_ones_an_artist_is_known_for() {
    let mut raw = raw();
    for (i, t) in raw.tracks.iter_mut().enumerate() {
        t.title = format!("Song {i}");
    }
    // An artist you've never played: two of the twenty are well known.
    let known: Vec<(String, String)> = raw.tracks.iter().filter(|t| t.id == "r2-al0-t7" || t.id == "r2-al1-t3").map(|t| (t.id.clone(), t.title.clone())).collect();
    raw.popular.insert("r2".into(), known.iter().map(|k| crate::db::popular::normalize_title(&k.1)).collect());
    let lib = lib_of(raw, &opts());
    let a = lib.artists.iter().position(|a| a.id == "r2").unwrap() as u32;
    assert_eq!(ids(&lib, &radio::artist_songs(&lib, a, 2)), [known[0].0.clone(), known[1].0.clone()]);
    assert_eq!(lib.tracks[lib.index[&known[0].0] as usize].hit, 1.0);
}

#[test]
fn songs_just_heard_or_skipped_come_up_less_in_radio() {
    let mut raw = raw();
    raw.listens.clear();
    raw.listens.push(("r2-al0-t1".into(), NOW - HOUR, false));
    raw.listens.push(("r2-al0-t2".into(), NOW - 2 * DAY, false));
    raw.listens.push(("r3-al0-t1".into(), NOW - HOUR, true));
    raw.listens.push(("j2-al0-t1".into(), NOW - 7 * DAY, true));
    raw.listens.push(("j3-al0-t1".into(), NOW - 20 * DAY, true));
    raw.listens.sort_by_key(|l| l.1);
    let lib = lib_of(raw, &opts());
    let taste = Taste::at(&lib, NOW);
    let t = |id: &str| taste.tired(lib.index[id]);
    assert!(t("r2-al0-t1") > t("r2-al0-t2") && t("r2-al0-t2") > 0.0, "the more recent, the more");
    assert_eq!(t("r2-al0-t3"), 0.0, "playing a song says nothing against its artist");
    assert!(t("r3-al0-t1") > t("r3-al0-t2") && t("r3-al0-t2") > 0.0, "a skip now counts a little against the artist");
    assert!(t("j2-al0-t1") > 0.0 && t("j2-al0-t1") < t("r3-al0-t1"), "and fades");
    assert_eq!(t("j2-al0-t2"), 0.0);
    assert_eq!(t("j3-al0-t1"), 0.0, "until it's forgotten");
    assert_eq!(Taste::new(&lib).tired(lib.index["r2-al0-t1"]), 0.0);
}

#[test]
fn a_daily_mix_changes_from_day_to_day_and_holds_still_within_one() {
    let mut raw = raw();
    // Forty favourites by one artist's neighbours: more than a mix takes.
    for i in 0..80u32 {
        raw.tracks.push(RawTrack { id: format!("fav{i}"), artist_id: format!("r{}", i % 2), album_id: "r0-al0".into(), duration_ms: 200_000, view_count: 5 + i % 7, last_viewed_at: Some((NOW - 5 * DAY) / 1000), ..Default::default() });
    }
    let lib = lib_of(raw, &opts());
    let taste = Taste::new(&lib);
    let on = |seed| {
        let m = engine::daily_mixes(&lib, &taste, &Ctx { seed, ..ctx() }, &HashSet::new());
        m[0].tracks.iter().filter(|(_, f)| *f).map(|(t, _)| *t).collect::<HashSet<u32>>()
    };
    let (today, tomorrow) = (on(7), on(8));
    assert_eq!(today, on(7));
    let same = today.intersection(&tomorrow).count();
    assert!(same * 10 < today.len() * 9, "{same} of {} favourites are the same", today.len());
}

#[test]
fn a_copy_on_this_device_stands_in_for_the_one_you_usually_play() {
    let mut raw = raw_with_copies();
    raw.tracks.iter_mut().find(|t| t.id == "r2-single").unwrap().view_count = 9;
    let lib = lib_of(raw, &opts());
    let play = |here: &[&str]| {
        let here: HashSet<String> = here.iter().map(|s| s.to_string()).collect();
        let taste = Taste::new(&lib).only(&lib, Some(&here));
        let got = radio::batch(&lib, &taste, &Seed::Artist("r2".into()), &[], &HashSet::new(), 9, 1, true, radio::LEAN_PLAIN);
        got.into_iter().map(|t| lib.tracks[taste.playing(t) as usize].id.clone()).collect::<Vec<_>>()
    };
    assert_eq!(play(&["r2-al0-t0"]), ["r2-al0-t0"], "the album cut, with the single out of reach");
    assert_eq!(play(&["r2-al0-t0", "r2-single"]), ["r2-single"]);
    assert!(play(&[]).is_empty());
}

/// A server that says what sounds alike, or doesn't.
struct Ears {
    near: Vec<String>,
    wait: std::time::Duration,
    asked: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl service::SoundsLike for Ears {
    async fn near(&self, _id: &str, _n: usize) -> Vec<String> {
        self.asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        tokio::time::sleep(self.wait).await;
        self.near.clone()
    }
}

fn ears(near: &[&str], wait_ms: u64) -> std::sync::Arc<Ears> {
    std::sync::Arc::new(Ears { near: near.iter().map(|s| s.to_string()).collect(), wait: std::time::Duration::from_millis(wait_ms), asked: Default::default() })
}

#[tokio::test]
async fn songs_the_server_hears_as_alike_join_the_radio_if_they_may_play() {
    let (s, db, _d) = service();
    // Nothing else ties these jazz songs to the rock seed.
    let near = ["j3-al1-t9", "h3-al1-t9", "j3-al1-t8", "not-here"];
    let e = ears(&near, 0);
    s.set_sounds_like(e.clone());
    s.set_options(MixOptions { exclude_artists: vec!["h3".into()], ..MixOptions::default() });
    let seed = Seed::Track("r0-al0-t0".into());
    let got = s.radio_ids(seed.clone(), HashSet::new(), None, 20, true).await.unwrap();
    assert_eq!(got[0], "r0-al0-t0");
    assert!(got.contains(&"j3-al1-t9".to_string()) && got.contains(&"j3-al1-t8".to_string()), "{got:?}");
    assert!(!got.contains(&"h3-al1-t9".to_string()), "an artist left out of mixes stays out");
    // The refill asks the server nothing new, and leaves out what's queued.
    let more = s.radio_ids(seed, got.iter().cloned().collect(), None, 20, false).await.unwrap();
    assert!(!more.is_empty() && more.iter().all(|i| !got.contains(i)));
    assert_eq!(e.asked.load(std::sync::atomic::Ordering::Relaxed), 1);
    drop(db);
}

#[tokio::test(start_paused = true)]
async fn a_slow_server_does_not_hold_up_the_radio() {
    let (s, _db, _d) = service();
    s.set_sounds_like(ears(&["j3-al1-t9"], 60_000));
    let before = tokio::time::Instant::now();
    let got = s.radio_ids(Seed::Track("r0-al0-t0".into()), HashSet::new(), None, 20, true).await.unwrap();
    assert_eq!(got.len(), 20, "Platter's own picks");
    assert!(before.elapsed() < std::time::Duration::from_secs(5), "{:?}", before.elapsed());
}

#[tokio::test]
async fn radio_away_from_the_server_is_made_of_the_songs_on_this_device() {
    let (s, _db, _d) = service();
    let here: HashSet<String> = (0..10).flat_map(|t| [format!("r2-al0-t{t}"), format!("j0-al0-t{t}")]).collect();
    let got = s.radio_ids(Seed::Artist("r0".into()), HashSet::new(), Some(here.clone()), 8, true).await.unwrap();
    assert_eq!(got.len(), 8, "a full batch, not what's left of one");
    assert!(got.iter().all(|i| here.contains(i)), "{got:?}");
    let more = s.suggestion_ids(&["r0-al0-t0".into()], &HashSet::new(), &HashSet::new(), Some(&here), 5).unwrap();
    assert!(!more.is_empty() && more.iter().all(|i| here.contains(i)), "{more:?}");
}

#[test]
fn copies_and_popular_songs_come_from_the_cache() {
    let (s, db, _d) = service();
    db.write(|c| {
        for id in ["r2-al0-t0", "r2-al1-t0"] {
            c.execute("INSERT OR REPLACE INTO versions (track_id, group_key, artist_id, status) VALUES (?1, 'g', 'r2', 'released')", [id])?;
        }
        c.execute("UPDATE tracks SET title = 'Low Tide' WHERE id = 'r2-al1-t0'", [])?;
        c.execute("UPDATE tracks SET title = 'Low Tide (Live)' WHERE id = 'r2-al0-t0'", [])?;
        let top = crate::db::popular::GlobalTop { songs: vec![crate::db::popular::GlobalSong { title: "Low Tide".into(), listens: 9, releases: vec![] }], ..Default::default() };
        c.execute(
            "INSERT INTO artist_info (artist_id, source, data, fetched_at, expires_at) VALUES ('r2', ?1, ?2, 0, 0)",
            rusqlite::params![crate::db::popular::GLOBAL_ROW, serde_json::to_string(&top).unwrap()],
        )?;
        Ok(())
    })
    .unwrap();
    let lib = s.lib().unwrap();
    assert!(may_play(&lib, "r2-al1-t0") && !may_play(&lib, "r2-al0-t0"));
    assert_eq!(lib.tracks[lib.index["r2-al1-t0"] as usize].hit, 1.0);
}

#[test]
fn songs_that_fit_stay_in_the_playlists_style_and_skip_what_it_has() {
    let lib = lib_of(raw(), &opts());
    let taste = Taste::new(&lib);
    let playlist: Vec<String> = (0..4).map(|t| format!("r0-al0-t{t}")).collect();
    let avoid: HashSet<String> = playlist.iter().cloned().collect();
    let picks = radio::fits(&lib, &taste, &playlist, &avoid, 8, 1);
    assert_eq!(picks.len(), 8);
    let ids: Vec<&str> = picks.iter().map(|t| lib.tracks[*t as usize].id.as_str()).collect();
    assert!(ids.iter().all(|id| !avoid.contains(*id)), "nothing the playlist has: {ids:?}");
    let rock = ids.iter().filter(|id| id.starts_with('r')).count();
    assert!(rock * 2 > ids.len(), "mostly in the playlist's style: {ids:?}");
    // One song once, whatever versions the library has.
    let songs: HashSet<u32> = picks.iter().map(|t| lib.tracks[*t as usize].song).collect();
    assert_eq!(songs.len(), picks.len());
    // Leaving out what's shown brings new songs.
    let mut more_avoid = avoid.clone();
    more_avoid.extend(ids.iter().map(|s| s.to_string()));
    let next = radio::fits(&lib, &taste, &playlist, &more_avoid, 8, 1);
    assert!(next.iter().all(|t| !picks.contains(t)));
    // Nothing to start from, nothing to suggest.
    assert!(radio::fits(&lib, &taste, &[], &HashSet::new(), 8, 1).is_empty());
}

#[test]
fn songs_that_fit_read_the_newest_additions_and_a_spread_of_the_rest() {
    let short: Vec<String> = (0..10).map(|i| i.to_string()).collect();
    assert_eq!(radio::fits_seeds(&short), short);
    let long: Vec<String> = (0..500).map(|i| i.to_string()).collect();
    let seeds = radio::fits_seeds(&long);
    assert_eq!(seeds.len(), radio::FITS_SEEDS);
    assert_eq!(seeds.last().unwrap(), "499");
    assert_eq!(seeds[0], "0");
    let set: HashSet<&String> = seeds.iter().collect();
    assert_eq!(set.len(), seeds.len());
}
