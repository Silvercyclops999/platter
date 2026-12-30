//! Finding a song's published lyrics when they're listed differently, and
//! using the song's transcription to tell which ones are sung. The lyrics
//! here are made up for the tests.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::check::{self, Point};
use super::lrclib::{self, Fit, Query, Record};
use super::*;
use crate::artistinfo::http::fake::FakeHttp;

const VERSE: &[&str] = &[
    "Woke up in a palace made of paper",
    "Every window painted gold by hand",
    "They keep calling me the marquis of nothing",
    "Sitting on a throne of borrowed sand",
    "Second morning and the walls are thinner",
    "Paper peeling where the painters stood",
    "Every servant learned to call me sir",
    "Nobody told me that it never would",
];
/// The same chorus under other verses: another version of the song.
const CHORUS: &[&str] = &["Wear it while it lasts tonight", "Every crown is rented from the past"];
const OTHER_VERSE: &[&str] = &[
    "Midnight on the bridge with no one watching",
    "Counting every headlight passing by",
    "Mama said you don't need any permission",
    "Just a reason and a place to cry",
    "Engines humming underneath the river",
    "Every tunnel echoes what we say",
];

/// Lines 5 s apart, a word every 400 ms, from `at(line start)`.
fn lrc(lines: &[&str], words: bool, at: impl Fn(u32) -> u32) -> String {
    let stamp = |t: u32| format!("{:02}:{:02}.{:02}", t / 60_000, (t / 1000) % 60, (t % 1000) / 10);
    lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let t = at(10_000 + i as u32 * 5000);
            if !words {
                return format!("[{}]{l}", stamp(t));
            }
            let ws: Vec<String> = l.split(' ').enumerate().map(|(k, w)| format!("<{}>{w}", stamp(t + k as u32 * 400))).collect();
            format!("[{}]{}", stamp(t), ws.join(" "))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// What a small speech model makes of the verse: one word in six wrong.
fn misheard(lines: &[&str]) -> Vec<String> {
    let mut n = 0;
    lines
        .iter()
        .map(|l| {
            l.split(' ')
                .map(|w| {
                    n += 1;
                    if w == "marquis" { "market" } else if n % 6 == 0 { "mumble" } else { w }
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

fn lyrics(text: &str) -> Lyrics {
    parse_lyrics_text(text)
}

fn song() -> Vec<&'static str> {
    [VERSE, CHORUS].concat()
}

fn heard_text() -> String {
    let wrong = misheard(&song());
    lrc(&wrong.iter().map(String::as_str).collect::<Vec<_>>(), true, |t| t)
}

fn q(artist: &str, title: &str) -> Query {
    Query { artist: artist.into(), title: title.into(), album: "Album".into(), duration_ms: 200_000 }
}

fn rec(artist: &str, title: &str) -> Record {
    Record { artist_name: artist.into(), track_name: title.into(), duration: Some(200.0), plain_lyrics: Some("Words".into()), ..Default::default() }
}

#[test]
fn a_song_is_found_however_its_artists_and_title_are_written() {
    let song = q("Ana West & Bo Blake", "Paper Crown (feat. Cy) [Remastered 2011]");
    for (artist, title, fit) in [
        ("Ana West & Bo Blake", "Paper Crown (Remastered 2011)", Some(Fit::Same)),
        ("Ana West, Bo Blake", "Paper Crown", Some(Fit::Edition)),
        ("Ana West feat. Bo Blake", "Paper Crown", Some(Fit::Edition)),
        ("Ana West", "paper crown", Some(Fit::Edition)),
        ("Bo Blake", "Paper Crown", Some(Fit::Edition)),
        ("Ana West", "Paper Crown (Demo)", Some(Fit::Version)),
        ("Someone Else", "Paper Crown", None),
        ("Ana West", "Paper Crown Two", None),
    ] {
        assert_eq!(lrclib::fit(&song, &rec(artist, title)), fit, "{artist} / {title}");
    }
    assert_eq!(lrclib::fit(&q("Ana", "Song [V2] (prod. Bo)"), &rec("Ana", "Song")), Some(Fit::Version));
    // A remix or another title in brackets is never just an edition.
    for title in ["Song (Explicit Remix)", "Song (Stereotypes Remix)"] {
        assert_eq!(lrclib::fit(&q("Ana", "Song"), &rec("Ana", title)), Some(Fit::Version), "{title}");
    }
    assert_eq!(lrclib::fit(&q("Ana", "Intro"), &rec("Ana", "Intro (Monologue)")), None);
    assert_eq!(lrclib::fit(&q("Ana", "Song (Instrumental)"), &rec("Ana", "Song")), None);
}

#[test]
fn a_title_loses_only_its_notes() {
    use candidates::plain_title;
    for (title, plain) in [
        ("Don't Stop (Demo) [V2]", "Don't Stop"),
        ("Song - Live at the Hall", "Song"),
        ("Song (feat. Bo) - Remastered 2011", "Song"),
        ("Song feat. Bo", "Song"),
        ("Song (Take 2)", "Song"),
        ("Hold On (I'm Coming)", "Hold On (I'm Coming)"),
        ("(Take Me) Home", "(Take Me) Home"),
        ("Real Live Girl", "Real Live Girl"),
        ("Feat", "Feat"),
    ] {
        assert_eq!(plain_title(title), plain, "{title}");
    }
}

#[test]
fn other_versions_are_kept_only_when_nothing_has_the_songs_own_title() {
    let body = |r: &[Record]| serde_json::to_vec(r).unwrap();
    let hits = lrclib::search_hits(&q("Ana", "Song"), &body(&[rec("Ana", "Song (Live)"), rec("Ana", "Song")])).unwrap();
    assert_eq!(hits.iter().map(|r| r.track_name.as_str()).collect::<Vec<_>>(), ["Song"]);
    let many: Vec<Record> = (0..9).map(|i| rec("Ana", &format!("Song (Take {i})"))).collect();
    assert_eq!(lrclib::search_hits(&q("Ana", "Song"), &body(&many)).unwrap().len(), 5);
}

#[test]
fn a_rough_transcription_vouches_for_the_words_sung() {
    let heard = lyrics(&heard_text());
    let right = song().join("\n");
    let m = check::judge_song(&heard, &lyrics(&right)).expect("the words sung");
    assert!(m.score > 0.6 && m.timing_fits, "{m:?}");
    // Another version: the chorus is there, the verses aren't.
    let other = [CHORUS, OTHER_VERSE, CHORUS].concat().join("\n");
    assert_eq!(check::judge_song(&heard, &lyrics(&other)), None);
    // Only a snippet of the song written down.
    assert_eq!(check::judge_song(&heard, &lyrics(&CHORUS.join("\n"))), None);
    // Too little heard to say.
    assert_eq!(check::judge_song(&lyrics(&lrc(&VERSE[..2], true, |t| t)), &lyrics(&right)), None);
}

#[test]
fn timing_is_moved_stretched_or_given_up() {
    let heard = lyrics(&heard_text());
    let points = |at: &dyn Fn(u32) -> u32| check::judge_song(&heard, &lyrics(&lrc(&song(), false, at))).expect("the words match");
    let m = points(&|t| t);
    assert_eq!((m.timing_fits, m.points), (true, vec![]));
    let m = points(&|t| t + 1500);
    assert!(m.timing_fits);
    assert!(matches!(m.points[..], [Point { offset_ms: -1500, .. }]), "{m:?}");
    // Put together differently: every other line a long way off.
    let m = points(&|t| if (t / 5000).is_multiple_of(2) { t } else { t + 9000 });
    assert!(!m.timing_fits && m.points.is_empty(), "{m:?}");
}

struct NoServer;

#[async_trait]
impl ServerLyrics for NoServer {
    async fn lyrics(&self, _: &str) -> AppResult<Option<Lyrics>> {
        Ok(None)
    }
}

struct Fx {
    svc: LyricsService,
    http: Arc<FakeHttp>,
    db: DbHandle,
    _dir: tempfile::TempDir,
}

/// A phone: no speech model, so no check against the recording. "901" is an
/// unreleased version of a song by two artists.
fn phone() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let db = DbHandle::open(dir.path().join("m.db")).unwrap();
    db.write(|c| {
        c.execute_batch(
            r#"
            INSERT INTO artists (id, title, sort_title) VALUES ('7', 'Ana West', 'Ana West');
            INSERT INTO albums (id, title, sort_title, artist_id, artist_title, format, subformats, track_count)
              VALUES ('90', 'Vault', 'Vault', '7', 'Ana West', 'album', '["demo"]', 4);
            INSERT INTO tracks (id, title, album_id, album_title, artist_id, artist_title, track_artist, duration_ms, part_key)
              VALUES ('901', 'Paper Crown [V2]', '90', 'Vault', '7', 'Ana West', 'Bo Blake & Ana West', 65000, '/p/9');
            "#,
        )?;
        Ok(())
    })
    .unwrap();
    let http = Arc::new(FakeHttp::new());
    let sw = Switches { lrclib: Arc::new(AtomicBool::new(true)), ..Default::default() };
    let svc = LyricsService::with_gap(db.clone(), http.clone(), Arc::new(NoServer), sw, Duration::from_millis(1));
    Fx { svc, http, db, _dir: dir }
}

impl Fx {
    /// The song as this title, credit and album artist instead.
    fn called(&self, title: &str, credit: &str, album_artist: &str) {
        let set = "UPDATE tracks SET title = ?1, track_artist = ?2, artist_title = ?3 WHERE id = '901'";
        self.db.write(|c| Ok(c.execute(set, params![title, credit, album_artist])?)).unwrap();
        self.db.write(|c| Ok(c.execute("UPDATE albums SET subformats = '[]' WHERE id = '90'", [])?)).unwrap();
    }

    /// What a search for `artist` and `title` answers.
    fn found(&self, artist: &str, title: &str, track: &str, by: &str, text: &str) {
        let (artist, title) = (artist.replace(' ', "+"), title.replace(' ', "+"));
        self.http.route(
            &format!("api/search?artist_name={artist}&track_name={title}"),
            200,
            &serde_json::json!([{ "trackName": track, "artistName": by, "duration": 65.0, "syncedLyrics": text }]).to_string(),
        );
    }

    fn nothing_else(&self) {
        self.http.route("api/get", 404, "{}");
        self.http.route("api/search", 200, "[]");
    }

    /// LRCLIB lists the song under "Ana West", without the version note.
    fn listed(&self, text: &str) {
        self.http.route("api/get", 404, "{}");
        self.http.route(
            "api/search?artist_name=Ana+West&track_name=Paper+Crown",
            200,
            &serde_json::json!([{ "trackName": "Paper Crown", "artistName": "Ana West", "albumName": "Single", "duration": 65.0, "syncedLyrics": text }]).to_string(),
        );
        self.http.route("api/search", 200, "[]");
    }

    fn written_down(&self) {
        let now = crate::db::queries::now_s();
        assert!(self.db.write(|c| user::put_auto(c, "901", &heard_text(), "small", now)).unwrap());
    }
}

#[tokio::test]
async fn an_unreleased_song_gets_the_published_words_once_it_was_heard() {
    let f = phone();
    f.listed(&lrc(&song(), false, |t| t + 2000));
    // Found, but for another version: held back until the song itself is heard.
    let s = f.svc.shown("901").await.unwrap().unwrap();
    assert_eq!(s.notice, Some(Notice::VersionHeld));
    f.written_down();
    let s = f.svc.shown("901").await.unwrap().unwrap();
    assert_eq!((s.notice, s.check, s.lyrics.source), (None, Some(Note::Checked), LyricsSource::Lrclib));
    assert!(s.lyrics.timed.iter().any(|l| l.text.contains("marquis")), "the real word, not the misheard one");
    assert_eq!((s.auto_offset_ms, s.lyrics.timed[0].start_ms), (-2000, 10_000), "moved into time with the singing");
}

#[tokio::test]
async fn words_from_a_different_cut_take_the_times_heard() {
    let f = phone();
    // The right words, with timing that jumps back and forth.
    f.listed(&lrc(&song(), false, |t| if (t / 5000).is_multiple_of(2) { t } else { t + 14_000 }));
    f.written_down();
    let s = f.svc.shown("901").await.unwrap().unwrap();
    assert_eq!(s.lyrics.source, LyricsSource::Lrclib);
    assert!(s.timed_here && s.lyrics.synced);
    let starts: Vec<u32> = s.lyrics.timed.iter().map(|l| l.start_ms).collect();
    assert_eq!(starts[0], 10_000);
    assert!(starts.is_sorted());
}

#[tokio::test]
async fn another_songs_words_never_replace_what_was_heard() {
    let f = phone();
    f.listed(&lrc(&[OTHER_VERSE, CHORUS].concat(), false, |t| t));
    f.written_down();
    assert_eq!(f.svc.shown("901").await.unwrap().unwrap().lyrics.source, LyricsSource::Auto);
}

#[tokio::test]
async fn a_miss_asks_a_few_times_and_is_remembered() {
    let f = phone();
    f.http.route("api/get", 404, "{}");
    f.http.route("api/search", 200, "[]");
    assert_eq!(f.svc.shown("901").await.unwrap(), None);
    let asked = f.http.urls();
    // As credited, under the lead artist, then the title alone under each name.
    assert_eq!(asked.len(), 6, "{asked:#?}");
    assert!(asked[4].ends_with("artist_name=Bo+Blake&track_name=Paper+Crown"), "{asked:#?}");
    assert!(asked[5].ends_with("artist_name=Ana+West&track_name=Paper+Crown"), "{asked:#?}");
    f.svc.shown("901").await.unwrap();
    assert_eq!(f.http.urls().len(), 6, "remembered");
    f.svc.look_again("901").await.unwrap();
    f.svc.shown("901").await.unwrap();
    assert_eq!(f.http.urls().len(), 12, "Look again asks everything again");
}

#[tokio::test]
async fn lyrics_saved_in_the_file_are_used() {
    let f = phone();
    f.http.route("api/get", 404, "{}");
    f.http.route("api/search", 200, "[]");
    let tags = crate::tags::FileTags { lyrics: Some(lrc(VERSE, false, |t| t)), ..Default::default() };
    f.db.write(|c| crate::tags::store::save(c, "/p/9", crate::tags::store::Status::Ok, &tags, 1)).unwrap();
    let s = f.svc.shown("901").await.unwrap().unwrap();
    assert_eq!((s.lyrics.source, s.pick.as_deref()), (LyricsSource::File, Some("file")));
    assert!(s.lyrics.synced && !s.borrowed_timing);
    assert!(f.http.urls().is_empty(), "nothing asked online");
    f.svc.choose("901", Some("file".into())).await.unwrap();
    assert!(f.svc.shown("901").await.unwrap().unwrap().chosen);
}

#[tokio::test]
async fn the_users_own_words_go_before_the_ones_in_the_file() {
    let f = phone();
    f.nothing_else();
    let tags = crate::tags::FileTags { lyrics: Some(lrc(VERSE, false, |t| t)), ..Default::default() };
    f.db.write(|c| crate::tags::store::save(c, "/p/9", crate::tags::store::Status::Ok, &tags, 1)).unwrap();
    f.svc.save_own("901", "My own words\nas I hear them", false).await.unwrap();
    assert_eq!(f.svc.shown("901").await.unwrap().unwrap().lyrics.source, LyricsSource::User);
}

#[tokio::test]
async fn a_mixtape_hosts_own_song_isnt_shown_for_someone_elses() {
    let f = phone();
    f.called("Intro", "Cy Young", "Host Dee");
    let theirs = lrc(&[OTHER_VERSE, CHORUS].concat(), false, |t| t);
    f.found("Host Dee", "Intro", "Intro", "Host Dee", &theirs);
    f.nothing_else();
    assert_eq!(f.svc.shown("901").await.unwrap(), None);
    // Found all the same, for Wrong lyrics?, and never put before what was heard.
    assert_eq!(f.svc.candidates("901").await.unwrap().items.len(), 1);
    f.written_down();
    assert_eq!(f.svc.shown("901").await.unwrap().unwrap().lyrics.source, LyricsSource::Auto);
}

#[tokio::test]
async fn a_demos_words_wait_until_they_are_heard_whatever_the_settings() {
    let f = phone();
    f.svc.inner.sw.released_ok.store(true, Ordering::Relaxed);
    f.called("Paper Crown", "Ana West", "Ana West");
    f.found("Ana West", "Paper Crown", "Paper Crown (Demo)", "Ana West", &lrc(&song(), false, |t| t));
    f.nothing_else();
    assert_eq!(f.svc.shown("901").await.unwrap().unwrap().notice, Some(Notice::VersionHeld));
    f.written_down();
    let s = f.svc.shown("901").await.unwrap().unwrap();
    assert_eq!((s.lyrics.source, s.check), (LyricsSource::Lrclib, Some(Note::Checked)));
}

#[tokio::test]
async fn another_version_found_first_doesnt_end_the_search() {
    let f = phone();
    f.called("Paper Crown", "Ana West & Bo Blake", "Ana West");
    let other = lrc(OTHER_VERSE, false, |t| t);
    f.found("Ana West %26 Bo Blake", "Paper Crown", "Paper Crown (Remix)", "Ana West & Bo Blake", &other);
    f.found("Ana West", "Paper Crown", "Paper Crown", "Ana West", &lrc(&song(), false, |t| t));
    f.nothing_else();
    let s = f.svc.shown("901").await.unwrap().unwrap();
    assert!(s.notice.is_none() && s.lyrics.timed[0].text.starts_with("Woke up"), "{s:?}");
}

#[tokio::test]
async fn words_the_song_doesnt_back_dont_end_the_search() {
    let f = phone();
    f.called("Paper Crown", "Ana West", "Ana West");
    // The lookup has another song's words; the right ones are only searchable.
    let wrong = serde_json::json!({ "trackName": "Paper Crown", "artistName": "Ana West", "duration": 65.0, "syncedLyrics": lrc(OTHER_VERSE, false, |t| t) });
    f.http.route("api/get", 200, &wrong.to_string());
    f.found("Ana West", "Paper Crown", "Paper Crown", "Ana West", &lrc(&song(), false, |t| t));
    f.nothing_else();
    f.written_down();
    let s = f.svc.shown("901").await.unwrap().unwrap();
    assert!(s.check == Some(Note::Checked) && s.lyrics.timed[0].text.starts_with("Woke up"), "{s:?}");
}

#[tokio::test]
async fn an_instrumental_never_gets_the_songs_words() {
    let f = phone();
    f.called("Paper Crown (Instrumental)", "Ana West", "Ana West");
    f.svc.inner.sw.released_ok.store(true, Ordering::Relaxed);
    f.http.route("api/get", 404, "{}");
    f.http.route("api/search", 200, &serde_json::json!([{ "trackName": "Paper Crown", "artistName": "Ana West", "duration": 65.0, "plainLyrics": song().join("\n") }]).to_string());
    assert_eq!(f.svc.shown("901").await.unwrap().unwrap().notice, Some(Notice::Instrumental));
    assert_eq!(f.http.urls().len(), 2, "no wider search");
}

#[tokio::test]
async fn a_guest_credit_is_asked_again_with_the_lead_artist_alone() {
    let f = phone();
    f.called("Paper Crown", "Ana West feat. Bo Blake", "Ana West");
    f.found("Ana West", "Paper Crown", "Paper Crown", "Ana West", &lrc(&song(), false, |t| t));
    f.nothing_else();
    assert_eq!(f.svc.shown("901").await.unwrap().unwrap().lyrics.source, LyricsSource::Lrclib);
}

#[tokio::test]
async fn a_wider_search_that_fails_is_asked_again() {
    let f = phone();
    f.http.route("api/get", 404, "{}");
    f.http.route("Crown+%5BV2%5D", 200, "[]");
    f.http.fail("api/search");
    assert_eq!(f.svc.shown("901").await.unwrap().unwrap().notice, Some(Notice::Unavailable));
    let asked = f.http.urls().len();
    f.listed(&lrc(&song(), false, |t| t));
    f.written_down();
    assert_eq!(f.svc.shown("901").await.unwrap().unwrap().lyrics.source, LyricsSource::Lrclib);
    assert!(f.http.urls()[asked..].iter().all(|u| !u.contains("V2")), "only the ones that failed");
}

#[tokio::test]
async fn pasted_words_take_their_time_from_what_was_heard() {
    let f = phone();
    f.nothing_else();
    f.written_down();
    let pasted = format!("[Verse 1]\n{}\n\n[Post-Chorus x2]\n{}\n[Everybody now]", VERSE.join("\n"), CHORUS.join("\n"));
    f.svc.save_own("901", &pasted, true).await.unwrap();
    assert_eq!(f.svc.own("901").await.unwrap().unwrap().text, pasted, "kept as pasted");
    let s = f.svc.shown("901").await.unwrap().unwrap();
    let l = &s.lyrics;
    assert_eq!((l.source, l.synced, s.timed_here), (LyricsSource::User, true, true));
    let at = |start: &str| l.timed.iter().find(|t| t.text.starts_with(start)).unwrap_or_else(|| panic!("{start}: {l:?}"));
    assert_eq!(at("Woke up").start_ms, 10_000);
    assert_eq!((at("They keep").start_ms, at("They keep").text.as_str()), (20_000, "They keep calling me the marquis of nothing"));
    assert!(l.timed.iter().all(|t| !t.text.contains("Verse") && !t.text.contains("Chorus")), "section labels aren't sung");
    at("[Everybody");
    // Correcting them later still follows the song.
    f.svc.save_own("901", &pasted.replace("palace", "castle"), true).await.unwrap();
    let l = f.svc.shown("901").await.unwrap().unwrap().lyrics;
    assert!(l.synced && l.timed[0].text == "Woke up in a castle made of paper", "{l:?}");
}

#[tokio::test]
async fn the_editor_knows_whose_times_it_shows() {
    let f = phone();
    f.nothing_else();
    f.written_down();
    let heard = f.svc.own("901").await.unwrap().unwrap();
    assert!(heard.from_heard && heard.auto.is_some());
    // Saved as it was: still the transcription's times.
    f.svc.save_own("901", &heard.text, true).await.unwrap();
    let own = f.svc.own("901").await.unwrap().unwrap();
    assert!(own.from_heard && own.auto.is_none());
    // Timed by hand: theirs.
    f.svc.save_own("901", "[00:01.23]Woke up in a palace made of paper", true).await.unwrap();
    assert!(!f.svc.own("901").await.unwrap().unwrap().from_heard);
}

#[tokio::test]
async fn words_pasted_before_the_song_was_heard_follow_it_afterwards() {
    let f = phone();
    f.nothing_else();
    f.svc.save_own("901", &song().join("\n"), true).await.unwrap();
    assert!(!f.svc.shown("901").await.unwrap().unwrap().lyrics.synced);
    let now = crate::db::queries::now_s();
    assert!(!f.db.write(|c| user::put_auto(c, "901", &heard_text(), "small", now)).unwrap(), "theirs stay");
    let l = f.svc.shown("901").await.unwrap().unwrap().lyrics;
    assert_eq!((l.source, l.synced), (LyricsSource::User, true));
}

#[tokio::test]
async fn pasted_words_that_arent_the_songs_stay_without_timing() {
    let f = phone();
    f.nothing_else();
    f.written_down();
    f.svc.save_own("901", &OTHER_VERSE.join("\n"), true).await.unwrap();
    let l = f.svc.shown("901").await.unwrap().unwrap().lyrics;
    assert_eq!((l.source, l.synced, l.lines.len()), (LyricsSource::User, false, OTHER_VERSE.len()));
}

#[tokio::test]
async fn the_web_search_asks_for_the_song_without_its_version() {
    let f = phone();
    assert_eq!(f.svc.web_search("901").await.unwrap(), "https://www.google.com/search?q=Paper+Crown+Bo+Blake+%26+Ana+West+lyrics");
    assert!(f.svc.web_search("nope").await.is_err());
}
