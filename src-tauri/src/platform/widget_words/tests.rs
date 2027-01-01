use super::*;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::lyrics::candidates::Notice;
use crate::plex::details::{LyricLine, Lyrics};

fn song(title: &str) -> NowPlaying {
    NowPlaying { title: title.into(), artist: "Artist".into(), album: "Album".into(), duration_ms: 200_000, cover: None, explicit: false }
}

fn feed(dir: &Path) -> (WordsFeed, Arc<AtomicUsize>) {
    let n = Arc::new(AtomicUsize::new(0));
    let c = n.clone();
    (
        WordsFeed::new(
            dir.to_path_buf(),
            Box::new(move || {
                c.fetch_add(1, Ordering::Relaxed);
            }),
        ),
        n,
    )
}

fn read(dir: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(dir.join(WORDS_FILE)).unwrap()).unwrap()
}

fn secs(ms: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(1_800_000_000_000 + ms)
}

fn timed(lines: &[(u32, &str)]) -> Words {
    Words::Timed(lines.iter().map(|(ms, t)| WordsLine { ms: *ms, text: (*t).into() }).collect())
}

fn shown(synced: bool, timed: &[(u32, &str)], plain: &[&str]) -> Shown {
    Shown {
        lyrics: Lyrics {
            synced,
            lines: plain.iter().map(|s| (*s).to_owned()).collect(),
            timed: timed.iter().map(|(ms, t)| LyricLine { start_ms: *ms, text: (*t).into(), words: vec![], guess: false }).collect(),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Starts "One" playing at 10 s into the song, at second 0 of the test.
fn playing_one(f: &mut WordsFeed, t0: Instant) -> NowPlaying {
    let one = song("One");
    f.update(Some(("1", &one)), Playback::Playing(10_000), true, CarWords::Car, secs(0), t0);
    one
}

#[test]
fn looks_first_then_writes_the_timed_lines_once() {
    let dir = tempfile::tempdir().unwrap();
    let (mut f, n) = feed(dir.path());
    let t0 = Instant::now();
    let one = playing_one(&mut f, t0);
    let v = read(dir.path());
    assert_eq!(v["state"], "looking");
    assert_eq!(v["title"], "One");
    assert_eq!(v["song"], "1");
    assert_eq!(v["card"], "car");
    assert_eq!(v["playing"], true);
    assert_eq!(v["position_ms"], 10_000);
    assert_eq!(v["at"], 1_800_000_000.0);
    assert_eq!(n.load(Ordering::Relaxed), 1);

    let later = t0 + Duration::from_secs(2);
    assert!(f.set_words("1", timed(&[(9_000, "First line"), (12_000, ""), (14_000, "Second line")]), later));
    let v = read(dir.path());
    assert_eq!(v["state"], "timed");
    assert_eq!(v["lines"][0]["text"], "First line");
    assert_eq!(v["lines"][1]["text"], "", "a gap between verses stays");
    assert_eq!(v["lines"][2]["ms"], 14_000);
    assert_eq!(n.load(Ordering::Relaxed), 2);

    // Steady playback changes nothing.
    for i in 1..20u64 {
        f.update(Some(("1", &one)), Playback::Playing(10_000 + i * 250), true, CarWords::Car, secs(i * 250), later + Duration::from_millis(i * 250));
    }
    // The same words again change nothing either.
    assert!(f.set_words("1", timed(&[(9_000, "First line"), (12_000, ""), (14_000, "Second line")]), later + Duration::from_secs(10)));
    assert_eq!(n.load(Ordering::Relaxed), 2);
}

#[test]
fn a_song_without_words_or_with_untimed_words_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let (mut f, _) = feed(dir.path());
    let t0 = Instant::now();
    playing_one(&mut f, t0);
    f.set_words("1", Words::None, t0 + Duration::from_secs(2));
    assert_eq!(read(dir.path())["state"], "none");
    f.set_words("1", Words::Untimed, t0 + Duration::from_secs(4));
    let v = read(dir.path());
    assert_eq!(v["state"], "untimed");
    assert_eq!(v["lines"].as_array().unwrap().len(), 0);
}

#[test]
fn words_that_change_mid_song_are_written_again() {
    let dir = tempfile::tempdir().unwrap();
    let (mut f, n) = feed(dir.path());
    let t0 = Instant::now();
    playing_one(&mut f, t0);
    f.set_words("1", timed(&[(9_000, "Green")]), t0 + Duration::from_secs(2));
    // A nudge, a new pick or a finished transcription.
    f.set_words("1", timed(&[(9_400, "Grinch")]), t0 + Duration::from_secs(4));
    let v = read(dir.path());
    assert_eq!(v["lines"][0]["text"], "Grinch");
    assert_eq!(v["lines"][0]["ms"], 9_400);
    assert_eq!(n.load(Ordering::Relaxed), 3);
}

#[test]
fn a_seek_or_a_stall_is_written_so_the_lines_keep_up_but_jitter_isnt() {
    let dir = tempfile::tempdir().unwrap();
    let (mut f, n) = feed(dir.path());
    let t0 = Instant::now();
    let one = playing_one(&mut f, t0);
    // 0.2 s off where it should be: report jitter.
    f.update(Some(("1", &one)), Playback::Playing(12_200), true, CarWords::Car, secs(2_000), t0 + Duration::from_secs(2));
    assert_eq!(n.load(Ordering::Relaxed), 1);
    // A stall: 0.6 s behind.
    f.update(Some(("1", &one)), Playback::Playing(13_400), true, CarWords::Car, secs(4_000), t0 + Duration::from_secs(4));
    assert_eq!(n.load(Ordering::Relaxed), 2);
    assert_eq!(read(dir.path())["position_ms"], 13_400);
    // A seek ahead.
    f.update(Some(("1", &one)), Playback::Playing(90_000), true, CarWords::Car, secs(6_000), t0 + Duration::from_secs(6));
    assert_eq!(n.load(Ordering::Relaxed), 3);
    // Paused, then moved while paused.
    f.update(Some(("1", &one)), Playback::Paused(91_000), true, CarWords::Car, secs(8_000), t0 + Duration::from_secs(8));
    assert_eq!(read(dir.path())["playing"], false);
    f.update(Some(("1", &one)), Playback::Paused(30_000), true, CarWords::Car, secs(10_000), t0 + Duration::from_secs(10));
    assert_eq!(read(dir.path())["position_ms"], 30_000);
    assert_eq!(n.load(Ordering::Relaxed), 5);
}

#[test]
fn the_same_position_seen_later_is_not_a_stall() {
    // Settings or a cover arriving re-run the update with the last position
    // the player gave: that position was true when it was given, not now.
    let dir = tempfile::tempdir().unwrap();
    let (mut f, n) = feed(dir.path());
    let t0 = Instant::now();
    let one = playing_one(&mut f, t0);
    f.update(Some(("1", &one)), Playback::Playing(10_000), true, CarWords::Car, secs(5_000), t0 + Duration::from_secs(5));
    assert_eq!(n.load(Ordering::Relaxed), 1);
    assert_eq!(read(dir.path())["at"], 1_800_000_000.0);
}

#[test]
fn fast_skipping_writes_once_a_second_and_late_words_of_an_old_song_are_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let (mut f, n) = feed(dir.path());
    let t0 = Instant::now();
    for (i, t) in ["A", "B", "C"].iter().enumerate() {
        let s = song(t);
        let id = format!("{i}");
        f.update(Some((&id, &s)), Playback::Playing(0), true, CarWords::Car, secs(i as u64 * 100), t0 + Duration::from_millis(i as u64 * 100));
    }
    assert_eq!(n.load(Ordering::Relaxed), 1);
    assert_eq!(read(dir.path())["title"], "A");
    // A's words come back after the skip: not C's, so dropped.
    assert!(!f.set_words("0", timed(&[(0, "A's words")]), t0 + Duration::from_millis(400)));
    f.tick(t0 + Duration::from_millis(500));
    assert_eq!(n.load(Ordering::Relaxed), 1, "too soon");
    f.tick(t0 + Duration::from_millis(1_100));
    let v = read(dir.path());
    assert_eq!(v["title"], "C");
    assert_eq!(v["state"], "looking");
    assert_eq!(n.load(Ordering::Relaxed), 2);
}

#[test]
fn a_folder_that_cant_be_written_skips_the_reload() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("not-a-folder");
    std::fs::write(&file, b"x").unwrap();
    let (mut f, n) = feed(&file);
    playing_one(&mut f, Instant::now());
    assert_eq!(n.load(Ordering::Relaxed), 0);
}

#[test]
fn a_hidden_song_writes_no_song_and_no_words() {
    let dir = tempfile::tempdir().unwrap();
    let (mut f, _) = feed(dir.path());
    let t0 = Instant::now();
    let one = playing_one(&mut f, t0);
    f.set_words("1", timed(&[(9_000, "Secret line")]), t0 + Duration::from_secs(2));
    f.update(Some(("1", &one)), Playback::Playing(14_000), false, CarWords::Always, secs(4_000), t0 + Duration::from_secs(4));
    let v = read(dir.path());
    assert_eq!(v["hidden"], true);
    assert_eq!(v["card"], "always");
    assert_eq!(v["title"], "");
    assert_eq!(v["song"], "");
    assert_eq!(v["lines"].as_array().unwrap().len(), 0);
    assert!(!std::fs::read_to_string(dir.path().join(WORDS_FILE)).unwrap().contains("Secret"));
    assert_eq!(f.wants_lookup(t0 + Duration::from_secs(60)), None, "nothing is looked up for a hidden song");
}

#[test]
fn the_setting_reaches_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let (mut f, n) = feed(dir.path());
    let t0 = Instant::now();
    let one = playing_one(&mut f, t0);
    f.update(Some(("1", &one)), Playback::Playing(12_000), true, CarWords::Off, secs(2_000), t0 + Duration::from_secs(2));
    assert_eq!(read(dir.path())["card"], "off");
    assert_eq!(n.load(Ordering::Relaxed), 2);
}

#[test]
fn nothing_queued_keeps_the_last_song_paused() {
    let dir = tempfile::tempdir().unwrap();
    let (mut f, _) = feed(dir.path());
    let t0 = Instant::now();
    playing_one(&mut f, t0);
    f.update(None, Playback::Stopped, true, CarWords::Car, secs(2_000), t0 + Duration::from_secs(2));
    let v = read(dir.path());
    assert_eq!(v["title"], "One");
    assert_eq!(v["playing"], false);
}

#[test]
fn lookups_come_once_per_song_then_every_half_minute_while_it_plays() {
    let dir = tempfile::tempdir().unwrap();
    let (mut f, _) = feed(dir.path());
    let t0 = Instant::now();
    assert_eq!(f.wants_lookup(t0), None, "no song yet");
    let one = playing_one(&mut f, t0);
    assert_eq!(f.wants_lookup(t0).as_deref(), Some("1"));
    assert_eq!(f.wants_lookup(t0 + Duration::from_secs(1)), None, "one lookup at a time");
    f.set_words("1", Words::None, t0 + Duration::from_secs(1));
    assert_eq!(f.wants_lookup(t0 + Duration::from_secs(10)), None);
    assert_eq!(f.wants_lookup(t0 + LOOK_AGAIN).as_deref(), Some("1"), "again while it plays");
    f.set_words("1", Words::None, t0 + LOOK_AGAIN);
    // Paused: no need to look again.
    f.update(Some(("1", &one)), Playback::Paused(40_000), true, CarWords::Car, secs(40_000), t0 + Duration::from_secs(40));
    assert_eq!(f.wants_lookup(t0 + LOOK_AGAIN * 3), None);
    // Words changed somewhere (a pick, a check): looked up at once.
    f.words_changed(Some("1"));
    assert_eq!(f.wants_lookup(t0 + LOOK_AGAIN * 3).as_deref(), Some("1"));
    f.set_words("1", Words::None, t0 + LOOK_AGAIN * 3);
    f.words_changed(Some("2"));
    assert_eq!(f.wants_lookup(t0 + LOOK_AGAIN * 3), None, "another song's change isn't ours");
    // A new song: at once.
    let two = song("Two");
    f.update(Some(("2", &two)), Playback::Playing(0), true, CarWords::Car, secs(100_000), t0 + Duration::from_secs(100));
    assert_eq!(f.wants_lookup(t0 + Duration::from_secs(100)).as_deref(), Some("2"));
}

#[test]
fn a_lookup_that_never_answers_is_tried_again() {
    let dir = tempfile::tempdir().unwrap();
    let (mut f, _) = feed(dir.path());
    let t0 = Instant::now();
    playing_one(&mut f, t0);
    assert!(f.wants_lookup(t0).is_some());
    assert_eq!(f.wants_lookup(t0 + Duration::from_secs(19)), None);
    assert_eq!(f.wants_lookup(t0 + Duration::from_secs(20)).as_deref(), Some("1"));
}

#[test]
fn words_follow_what_the_lyrics_view_shows() {
    assert_eq!(Words::from_shown(None), Words::None, "a lookup that failed counts as none");
    let s = shown(true, &[(2_000, " Two "), (1_000, "One")], &[]);
    assert_eq!(Words::from_shown(Some(&s)), timed(&[(1_000, "One"), (2_000, "Two")]));
    let s = shown(false, &[], &["Just words", ""]);
    assert_eq!(Words::from_shown(Some(&s)), Words::Untimed);
    let s = shown(true, &[(0, ""), (5_000, "")], &[]);
    assert_eq!(Words::from_shown(Some(&s)), Words::None, "only gaps");
    let mut s = shown(true, &[(0, "Held back")], &[]);
    s.notice = Some(Notice::ChosenNone);
    assert_eq!(Words::from_shown(Some(&s)), Words::None, "the user chose no lyrics");
}

#[test]
fn long_songs_and_long_lines_are_cut() {
    let many: Vec<(u32, String)> = (0..MAX_LINES as u32 + 50).map(|i| (i * 1000, format!("line {i}"))).collect();
    let refs: Vec<(u32, &str)> = many.iter().map(|(m, t)| (*m, t.as_str())).collect();
    let Words::Timed(lines) = Words::from_shown(Some(&shown(true, &refs, &[]))) else { panic!() };
    assert_eq!(lines.len(), MAX_LINES);
    let long = "é".repeat(MAX_CHARS + 30);
    let Words::Timed(lines) = Words::from_shown(Some(&shown(true, &[(0, long.as_str())], &[]))) else { panic!() };
    assert_eq!(lines[0].text.chars().count(), MAX_CHARS + 1, "cut, with an ellipsis");
    assert!(lines[0].text.ends_with('…'));
}

#[test]
fn a_look_again_that_finds_nothing_keeps_the_timed_words() {
    // No signal on the road: the lyrics service may come back empty.
    let dir = tempfile::tempdir().unwrap();
    let (mut f, _) = feed(dir.path());
    let t0 = Instant::now();
    playing_one(&mut f, t0);
    assert!(f.wants_lookup(t0).is_some());
    f.set_words("1", timed(&[(9_000, "Kept")]), t0 + Duration::from_secs(1));
    assert!(f.wants_lookup(t0 + LOOK_AGAIN).is_some());
    f.set_words("1", Words::None, t0 + LOOK_AGAIN);
    assert_eq!(read(dir.path())["state"], "timed");
    // The user chose no lyrics: that one counts.
    f.words_changed(Some("1"));
    assert!(f.wants_lookup(t0 + LOOK_AGAIN + Duration::from_secs(1)).is_some());
    f.set_words("1", Words::None, t0 + LOOK_AGAIN + Duration::from_secs(2));
    assert_eq!(read(dir.path())["state"], "none");
}

#[test]
fn a_change_while_a_lookup_is_out_is_looked_up_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let (mut f, _) = feed(dir.path());
    let t0 = Instant::now();
    playing_one(&mut f, t0);
    assert!(f.wants_lookup(t0).is_some());
    f.words_changed(Some("1"));
    assert_eq!(f.wants_lookup(t0 + Duration::from_secs(1)), None, "one at a time");
    f.set_words("1", timed(&[(9_000, "Old")]), t0 + Duration::from_secs(2));
    assert_eq!(f.wants_lookup(t0 + Duration::from_secs(3)).as_deref(), Some("1"), "the change is looked up");
}

#[test]
fn a_new_song_starts_its_own_clock() {
    let dir = tempfile::tempdir().unwrap();
    let (mut f, _) = feed(dir.path());
    let t0 = Instant::now();
    let a = song("A");
    f.update(Some(("a", &a)), Playback::Playing(0), true, CarWords::Car, secs(0), t0);
    let b = song("B");
    f.update(Some(("b", &b)), Playback::Playing(0), true, CarWords::Car, secs(5_000), t0 + Duration::from_secs(5));
    let v = read(dir.path());
    assert_eq!(v["title"], "B");
    assert_eq!(v["at"], 1_800_000_005.0, "B started at its own time, not A's");
}

#[test]
fn with_the_setting_off_nothing_is_looked_up() {
    let dir = tempfile::tempdir().unwrap();
    let (mut f, _) = feed(dir.path());
    let t0 = Instant::now();
    let one = song("One");
    f.update(Some(("1", &one)), Playback::Playing(0), true, CarWords::Off, secs(0), t0);
    assert_eq!(f.wants_lookup(t0), None);
    f.update(Some(("1", &one)), Playback::Playing(2_000), true, CarWords::Always, secs(2_000), t0 + Duration::from_secs(2));
    assert_eq!(f.wants_lookup(t0 + Duration::from_secs(2)).as_deref(), Some("1"));
}

#[test]
fn two_look_agains_that_find_nothing_drop_the_words() {
    // "No lyrics" picked on this phone arrives with no event: the second
    // empty answer in a row counts.
    let dir = tempfile::tempdir().unwrap();
    let (mut f, _) = feed(dir.path());
    let t0 = Instant::now();
    playing_one(&mut f, t0);
    assert!(f.wants_lookup(t0).is_some());
    f.set_words("1", timed(&[(9_000, "Picked away")]), t0 + Duration::from_secs(1));
    assert!(f.wants_lookup(t0 + LOOK_AGAIN).is_some());
    f.set_words("1", Words::None, t0 + LOOK_AGAIN);
    assert_eq!(read(dir.path())["state"], "timed", "one empty answer keeps them");
    assert!(f.wants_lookup(t0 + LOOK_AGAIN * 2).is_some());
    f.set_words("1", Words::None, t0 + LOOK_AGAIN * 2);
    assert_eq!(read(dir.path())["state"], "none", "the second drops them");
}

#[test]
fn a_change_whose_lookup_never_answers_stays_a_change_when_asked_again() {
    let dir = tempfile::tempdir().unwrap();
    let (mut f, _) = feed(dir.path());
    let t0 = Instant::now();
    playing_one(&mut f, t0);
    assert!(f.wants_lookup(t0).is_some());
    f.set_words("1", timed(&[(9_000, "Old")]), t0 + Duration::from_secs(1));
    f.words_changed(Some("1"));
    assert!(f.wants_lookup(t0 + Duration::from_secs(2)).is_some());
    // No answer; asked again after the timeout.
    assert!(f.wants_lookup(t0 + Duration::from_secs(23)).is_some());
    f.set_words("1", Words::None, t0 + Duration::from_secs(24));
    assert_eq!(read(dir.path())["state"], "none", "the change goes through at once");
}
