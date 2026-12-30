//! Controller tests: commands → engine → events, with a capture output and
//! a local HTTP server. Covers the queue/playback rules end to end
//! and the play tracking signals.

use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::sync::broadcast;

use super::engine::EngineConfig;
use super::events::{
    AbLoop, ErrorPayload, EventSink, NO_SOUND_MESSAGE, OutputLost, PlayerState, PlayerStatus, PositionPayload,
    OFFLINE_SKIP_MESSAGE, SKIPPED_MESSAGE, STOPPED_MESSAGE, TrackingEvent, UNREACHABLE_MESSAGE, WAITING_MESSAGE,
};
use super::http::HttpConfig;
use super::output::{CaptureHandle, CaptureOutput, OutputDevice, OutputFormat, OutputState};
use super::player::{FAILURES_BEFORE_STOP, PlayerConfig, PlayerHandle, SessionActivate};
use super::queue::{AddAt, Repeat};
use super::source::{ContextKind, PlayContext};
use super::testutil::*;
use crate::model::Track;

const RATE: u32 = 44_100;

#[derive(Default)]
struct Sink {
    states: Mutex<Vec<PlayerState>>,
    positions: Mutex<Vec<PositionPayload>>,
    errors: Mutex<Vec<ErrorPayload>>,
    outputs: Mutex<Vec<OutputState>>,
    lost: Mutex<Vec<String>>,
}

impl EventSink for Sink {
    fn output(&self, s: &OutputState) {
        self.outputs.lock().push(s.clone());
    }
    fn output_lost(&self, l: &OutputLost) {
        self.lost.lock().push(l.device.clone());
    }
    fn state(&self, s: &PlayerState) {
        self.states.lock().push(s.clone());
    }
    fn position(&self, p: &PositionPayload) {
        self.positions.lock().push(*p);
    }
    fn error(&self, e: &ErrorPayload) {
        self.errors.lock().push(e.clone());
    }
}

struct Rig {
    server: TestServer,
    resolver: Arc<FakeResolver>,
    player: PlayerHandle,
    sink: Arc<Sink>,
    cap: CaptureHandle,
    tracking: broadcast::Receiver<TrackingEvent>,
    bodies: Vec<(String, Vec<u8>)>,
}

fn engine_cfg() -> EngineConfig {
    EngineConfig {
        buffer_ahead_ms: 2_000,
        ramp_ms: 0,
        declick_ms: 0,
        http: HttpConfig {
            min_backoff: Duration::from_millis(10),
            retry_window: Duration::from_secs(2),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Tracks "a".."" each `secs` long (distinct tones), served at /t/{id}.
async fn rig(ids: &[&str], secs: f32, realtime: bool, config: PlayerConfig) -> Rig {
    rig_with(ids, secs, config, |out| Box::new(if realtime { out.realtime() } else { out })).await
}

/// Like [`rig`], with the capture output wrapped as the test needs.
async fn rig_with(
    ids: &[&str],
    secs: f32,
    config: PlayerConfig,
    wrap: impl FnOnce(CaptureOutput) -> Box<dyn super::output::AudioOutput>,
) -> Rig {
    let server = TestServer::start().await;
    let resolver = FakeResolver::new(&server);
    let mut bodies = Vec::new();
    for (i, id) in ids.iter().enumerate() {
        let frames = (secs * RATE as f32) as usize;
        let body = wav_tone(RATE, 2, frames, 220.0 + 110.0 * i as f32, 0.5);
        server.add(&format!("/t/{id}"), Route { body: body.clone(), ..Default::default() });
        let mut t = track(id, if i % 2 == 0 { "A" } else { "B" }, &format!("/p/{id}"));
        t.duration_ms = (secs * 1000.0) as u64;
        resolver.tracks.lock().insert(id.to_string(), t);
        bodies.push((id.to_string(), body));
    }
    let (out, cap) = CaptureOutput::new(OutputFormat {
        sample_rate: RATE,
        channels: 2,
    });
    let sink = Arc::new(Sink::default());
    let player = PlayerHandle::spawn(
        tokio::runtime::Handle::current(),
        resolver.clone(),
        resolver.clone(),
        wrap(out),
        sink.clone(),
        PlayerConfig {
            engine: EngineConfig { device_timeout: config.engine.device_timeout, ..engine_cfg() },
            seed: Some(1),
            position_interval: Duration::from_millis(50),
            persist_debounce: Duration::from_millis(20),
            ..config
        },
    );
    let tracking = player.subscribe_tracking();
    Rig {
        server,
        resolver,
        player,
        sink,
        cap,
        tracking,
        bodies,
    }
}

fn ctx(ids: &[&str]) -> PlayContext {
    PlayContext {
        kind: ContextKind::Tracks,
        id: None,
        track_ids: Some(ids.iter().map(|s| s.to_string()).collect()),
    }
}

async fn next_tracking(
    rx: &mut broadcast::Receiver<TrackingEvent>,
    pred: impl Fn(&TrackingEvent) -> bool,
) -> TrackingEvent {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Ok(e)) if pred(&e) => return e,
            Ok(Ok(_)) => {}
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => {}
            _ => panic!("timed out waiting for tracking event"),
        }
    }
}

fn started(id: &'static str) -> impl Fn(&TrackingEvent) -> bool {
    move |e| matches!(e, TrackingEvent::TrackStarted { track, .. } if track.id == id)
}

fn ended(id: &'static str) -> impl Fn(&TrackingEvent) -> bool {
    move |e| matches!(e, TrackingEvent::TrackEnded { track, .. } if track.id == id)
}

async fn wait_state(player: &PlayerHandle, pred: impl Fn(&PlayerState) -> bool) -> PlayerState {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let s = player.state().await.unwrap();
        if pred(&s) {
            return s;
        }
        assert!(Instant::now() < deadline, "state never matched; last {s:?}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn concat(r: &Rig, ids: &[&str]) -> Vec<f32> {
    let mut out = Vec::new();
    for id in ids {
        let body = &r.bodies.iter().find(|b| b.0 == *id).unwrap().1;
        out.extend(decode_all(body, "wav").0);
    }
    out
}

fn tid(t: &Option<Track>) -> String {
    t.as_ref().map(|t| t.id.clone()).unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plays_a_context_gaplessly_with_tracking_signals() {
    let mut r = rig(&["a", "b", "c"], 0.3, false, PlayerConfig::default()).await;
    r.player
        .play_context(ctx(&["a", "b", "c"]), None, Some(false))
        .await
        .unwrap();
    let mut seq = Vec::new();
    loop {
        let e = next_tracking(&mut r.tracking, |_| true).await;
        match &e {
            TrackingEvent::TrackStarted { track, context, .. } => {
                assert_eq!(context.as_ref().unwrap().kind, ContextKind::Tracks);
                seq.push(format!("start {}", track.id));
            }
            TrackingEvent::TrackEnded {
                track,
                completed,
                skipped_at_ms,
                listened_ms,
                ..
            } => {
                assert!(*completed);
                assert!(skipped_at_ms.is_none());
                assert_eq!(*listened_ms, 300);
                seq.push(format!("end {}", track.id));
                if track.id == "c" {
                    break;
                }
            }
            _ => {}
        }
    }
    assert_eq!(
        seq,
        vec!["start a", "end a", "start b", "end b", "start c", "end c"]
    );
    let s = wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    // The context ended (repeat off): back to its first track, paused.
    assert_eq!(tid(&s.track), "a");
    assert_eq!(s.position_ms, 0);
    let want = concat(&r, &["a", "b", "c"]);
    assert_eq!(settled_samples(&r.cap, want.len()).await, want);
    let hist: Vec<String> = s.queue.history.iter().map(|i| i.track.id.clone()).collect();
    assert_eq!(hist, vec!["c", "b", "a"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn start_track_and_user_queue_order() {
    let mut r = rig(&["a", "b", "c", "q1", "q2"], 0.2, false, PlayerConfig::default()).await;
    // Queue before starting: add-to-queue then play-next.
    // Queued into an empty player: q2 becomes the (paused) current entry.
    r.player.queue_add(vec!["q2".into()], AddAt::End).await.unwrap();
    let s = r.player.state().await.unwrap();
    assert_eq!(s.status, PlayerStatus::Paused);
    assert_eq!(tid(&s.track), "q2");
    r.player.queue_add(vec!["q1".into()], AddAt::Next).await.unwrap();
    // A new context keeps the user queue and starts at the chosen track.
    r.player
        .play_context(ctx(&["a", "b", "c"]), Some("b".into()), Some(false))
        .await
        .unwrap();
    let mut order = Vec::new();
    while order.len() < 3 {
        if let TrackingEvent::TrackStarted { track, .. } =
            next_tracking(&mut r.tracking, |e| matches!(e, TrackingEvent::TrackStarted { .. })).await
        {
            order.push(track.id);
        }
    }
    assert_eq!(order, vec!["b", "q1", "c"]);
    assert_eq!(r.resolver.transcode_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn play_next_beats_add_to_queue_beats_context() {
    let mut r = rig(&["a", "b", "c", "e1", "n1"], 1.5, true, PlayerConfig::default()).await;
    r.player
        .play_context(ctx(&["a", "b", "c"]), None, Some(false))
        .await
        .unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.player.queue_add(vec!["e1".into()], AddAt::End).await.unwrap();
    r.player.queue_add(vec!["n1".into()], AddAt::Next).await.unwrap();
    let s = r.player.state().await.unwrap();
    let uq: Vec<String> = s.queue.user_queue.iter().map(|i| i.track.id.clone()).collect();
    assert_eq!(uq, vec!["n1", "e1"]);
    let nu: Vec<String> = s.queue.next_up.iter().map(|i| i.track.id.clone()).collect();
    assert_eq!(nu, vec!["b", "c"]);
    // Skip through and watch the order.
    let mut order = vec![];
    for _ in 0..3 {
        r.player.next().await.unwrap();
        if let TrackingEvent::TrackStarted { track, .. } =
            next_tracking(&mut r.tracking, |e| matches!(e, TrackingEvent::TrackStarted { .. })).await
        {
            order.push(track.id);
        }
    }
    assert_eq!(order, vec!["n1", "e1", "b"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn next_reports_a_skip_and_previous_follows_the_3s_rule() {
    let mut r = rig(&["a", "b"], 5.0, true, PlayerConfig::default()).await;
    r.player
        .play_context(ctx(&["a", "b"]), None, Some(false))
        .await
        .unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.player.next().await.unwrap();
    match next_tracking(&mut r.tracking, ended("a")).await {
        TrackingEvent::TrackEnded {
            completed,
            skipped_at_ms,
            ..
        } => {
            assert!(!completed);
            assert!(skipped_at_ms.is_some());
        }
        _ => unreachable!(),
    }
    next_tracking(&mut r.tracking, started("b")).await;
    // Past 3 s: previous restarts the track.
    r.player.pause().await.unwrap();
    r.player.seek(3_500).await.unwrap();
    match next_tracking(&mut r.tracking, |e| matches!(e, TrackingEvent::Seeked { .. })).await {
        TrackingEvent::Seeked { to_ms, .. } => assert_eq!(to_ms, 3_500),
        _ => unreachable!(),
    }
    r.player.previous().await.unwrap();
    let s = r.player.state().await.unwrap();
    assert_eq!(tid(&s.track), "b");
    assert_eq!(s.position_ms, 0);
    // Within 3 s: previous goes back to "a", from its start. It plays at
    // once, so on a busy machine a few blocks may be out before the state
    // is read; anywhere near the 3 s mark would mean it didn't restart.
    r.player.previous().await.unwrap();
    let s = r.player.state().await.unwrap();
    assert_eq!(tid(&s.track), "a");
    assert!(s.position_ms < 1_000, "{}", s.position_ms);
    next_tracking(&mut r.tracking, started("a")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_file_is_skipped_with_error_and_problem_logged() {
    let mut r = rig(&["a", "b", "c"], 0.3, false, PlayerConfig::default()).await;
    r.server.state.routes.lock().remove("/t/b");
    r.player
        .play_context(ctx(&["a", "b", "c"]), None, Some(false))
        .await
        .unwrap();
    next_tracking(&mut r.tracking, ended("c")).await;
    let errs = r.sink.errors.lock().clone();
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert_eq!(errs[0].message, SKIPPED_MESSAGE);
    assert_eq!(errs[0].track_id.as_deref(), Some("b"));
    assert_eq!(errs[0].kind, "notFound");
    let probs = r.player.problems();
    assert_eq!(probs.len(), 1);
    assert_eq!(probs[0].track_id, "b");
    // a then c, back to back.
    let want = concat(&r, &["a", "c"]);
    assert_eq!(settled_samples(&r.cap, want.len()).await, want);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn songs_failing_in_a_row_stop_with_one_message() {
    // The server refuses every song (a transcode it won't do): playback
    // stops after a few instead of running through the whole queue.
    let ids = ["f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8"];
    let mut r = rig(&ids, 0.3, false, PlayerConfig::default()).await;
    for id in ids {
        r.server.add(&format!("/t/{id}"), Route { status: Some(400), ..Default::default() });
        r.server.add(&format!("/x/{id}"), Route { status: Some(400), ..Default::default() });
    }
    r.player.play_context(ctx(&ids), None, Some(false)).await.unwrap();
    let s = wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    assert_eq!(tid(&s.track), ids[FAILURES_BEFORE_STOP - 1], "paused on the last one tried");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let errs = r.sink.errors.lock().clone();
    assert_eq!(errs.len(), FAILURES_BEFORE_STOP, "{errs:?}");
    assert!(errs[..FAILURES_BEFORE_STOP - 1].iter().all(|e| e.message == SKIPPED_MESSAGE), "{errs:?}");
    assert_eq!(errs.last().unwrap().message, STOPPED_MESSAGE);
    for id in &ids[FAILURES_BEFORE_STOP..] {
        assert!(r.server.state.ranges_for(&format!("/t/{id}")).is_empty(), "{id} was tried");
    }
    // Play tries the song it stopped on again.
    let id = ids[FAILURES_BEFORE_STOP - 1];
    let body = r.bodies.iter().find(|(i, _)| i == id).unwrap().1.clone();
    r.server.add(&format!("/t/{id}"), Route { body, ..Default::default() });
    r.player.resume().await.unwrap();
    match next_tracking(&mut r.tracking, |e| matches!(e, TrackingEvent::TrackStarted { .. })).await {
        TrackingEvent::TrackStarted { track, .. } => assert_eq!(track.id, id),
        _ => unreachable!(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn radio_refilling_with_songs_that_fail_still_stops() {
    // Endless radio keeps adding songs: none of them playing must not loop
    // forever.
    let ids = ["r1", "r2", "r3", "r4", "r5", "r6", "r7", "r8", "r9"];
    let r = rig(&ids, 0.3, false, PlayerConfig::default()).await;
    for id in ids {
        r.server.add(&format!("/t/{id}"), Route { status: Some(400), ..Default::default() });
        r.server.add(&format!("/x/{id}"), Route { status: Some(400), ..Default::default() });
    }
    *r.resolver.more_batches.lock() = vec![vec!["r3".into(), "r4".into()], vec!["r5".into(), "r6".into()], vec!["r7".into(), "r8".into()], vec!["r9".into()]];
    r.player.play_context(radio(&["r1", "r2"]), None, Some(false)).await.unwrap();
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let errs = r.sink.errors.lock().clone();
    assert_eq!(errs.len(), FAILURES_BEFORE_STOP, "{errs:?}");
    assert_eq!(errs.last().unwrap().message, STOPPED_MESSAGE);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repeat_with_every_song_failing_ends_after_one_pass() {
    let ids = ["p1", "p2", "p3"];
    let r = rig(&ids, 0.3, false, PlayerConfig::default()).await;
    for id in ids {
        r.server.state.routes.lock().remove(&format!("/t/{id}"));
    }
    r.player.set_repeat(Repeat::All).await.unwrap();
    r.player.play_context(ctx(&ids), None, Some(false)).await.unwrap();
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let errs = r.sink.errors.lock().clone();
    assert_eq!(errs.len(), 3, "{errs:?}");
    assert!(ids.iter().all(|id| r.server.state.ranges_for(&format!("/t/{id}")).len() == 1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_song_that_plays_resets_the_failure_count() {
    // Missing files spread through a queue are each skipped; only failures
    // in a row stop playback.
    let ids = ["g1", "g2", "g3", "g4", "g5", "g6", "g7", "g8", "g9"];
    let r = rig(&ids, 0.3, false, PlayerConfig::default()).await;
    for id in ["g1", "g2", "g3", "g5", "g6", "g7", "g8"] {
        r.server.state.routes.lock().remove(&format!("/t/{id}"));
    }
    r.player.play_context(ctx(&ids), None, Some(false)).await.unwrap();
    // Played to the end of the queue: the last song was fetched.
    // Played to the end of the queue: the last song was fetched, though
    // the four before it failed with only a song or two left.
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused && !r.server.state.ranges_for("/t/g9").is_empty()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let errs = r.sink.errors.lock().clone();
    assert_eq!(errs.len(), 7, "{errs:?}");
    assert!(errs.iter().all(|e| e.message == SKIPPED_MESSAGE), "{errs:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_first_track_skips_to_the_next() {
    let mut r = rig(&["a", "b"], 0.3, false, PlayerConfig::default()).await;
    r.server.state.routes.lock().remove("/t/a");
    r.player
        .play_context(ctx(&["a", "b"]), None, Some(false))
        .await
        .unwrap();
    next_tracking(&mut r.tracking, ended("b")).await;
    assert_eq!(r.player.problems().len(), 1);
    let want = concat(&r, &["b"]);
    assert_eq!(settled_samples(&r.cap, want.len()).await, want);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_next_track_failing_as_the_output_runs_dry_is_tried_once() {
    // The preloaded next fails just as the playing track runs out: the
    // failure must reach the player before the "ran dry" signal, or the
    // player picks the broken entry again and reports it twice.
    super::engine::HOLD_AFTER_FAIL.lock().push("held-gone".into());
    let mut r = rig(&["held-a", "held-gone", "held-c"], 0.3, false, PlayerConfig::default()).await;
    r.server.state.routes.lock().remove("/t/held-gone");
    r.player
        .play_context(ctx(&["held-a", "held-gone", "held-c"]), None, Some(false))
        .await
        .unwrap();
    next_tracking(&mut r.tracking, ended("held-c")).await;
    let errs = r.sink.errors.lock().clone();
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert_eq!(r.player.problems().len(), 1);
    assert_eq!(r.server.state.ranges_for("/t/held-gone").len(), 1, "fetched again");
    let want = concat(&r, &["held-a", "held-c"]);
    assert_eq!(settled_samples(&r.cap, want.len()).await, want);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_transfer_server_plays_queue_with_precache() {
    let dir = tempfile::tempdir().unwrap();
    let cache_dir = dir.path().join("cache");
    let mut r = rig(
        &["a", "b", "c"],
        1.0,
        true,
        PlayerConfig {
            cache_dir: Some(cache_dir.clone()),
            precache_count: 5,
            ..Default::default()
        },
    )
    .await;
    // The server aborts any transfer when a newer one starts, and is slowish.
    r.server.state.exclusive.store(true, std::sync::atomic::Ordering::SeqCst);
    for route in r.server.state.routes.lock().values_mut() {
        route.chunk_delay = Some(Duration::from_millis(15));
    }
    r.player
        .play_context(ctx(&["a", "b", "c"]), None, Some(false))
        .await
        .unwrap();
    next_tracking(&mut r.tracking, ended("c")).await;
    let want = concat(&r, &["a", "b", "c"]);
    assert_eq!(settled_samples(&r.cap, want.len()).await, want);
    assert!(r.sink.errors.lock().is_empty(), "{:?}", r.sink.errors.lock());
    assert!(r.player.problems().is_empty());
    // Never two transfers at once: the server never had to cut one off.
    assert_eq!(r.server.state.killed.load(std::sync::atomic::Ordering::SeqCst), 0);

    // Whatever landed in the cache is complete and intact, and the upcoming
    // tracks were pre-cached while "a" played.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let names: Vec<String> = std::fs::read_dir(&cache_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        let has = |id: &str| names.iter().any(|n| n.starts_with(&format!("{id}-")) && n.ends_with(".audio"));
        if has("b") && has("c") && !names.iter().any(|n| n.ends_with(".part")) {
            break;
        }
        assert!(Instant::now() < deadline, "cache incomplete: {names:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    for (id, body) in &r.bodies {
        let path = cache_dir.join(format!(
            "{}.audio",
            super::cache::cache_key(r.resolver.tracks.lock().get(id).unwrap())
        ));
        if path.exists() {
            assert_eq!(&std::fs::read(&path).unwrap(), body, "cached {id}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn precache_count_setting_limits_how_far_ahead_is_fetched() {
    let dir = tempfile::tempdir().unwrap();
    let cache_dir = dir.path().join("cache");
    let mut r = rig(
        &["a", "b", "c", "d", "e"],
        8.0,
        true,
        PlayerConfig {
            cache_dir: Some(cache_dir.clone()),
            ..Default::default()
        },
    )
    .await;
    let cached = |id: &str| {
        std::fs::read_dir(&cache_dir).into_iter().flatten().flatten().any(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with(&format!("{id}-")) && n.ends_with(".audio")
        })
    };
    let wait_for = |ids: &'static [&'static str]| {
        let cached = &cached;
        async move {
            let deadline = Instant::now() + Duration::from_secs(15);
            while !ids.iter().all(|id| cached(id)) {
                assert!(Instant::now() < deadline, "never cached {ids:?}");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    };

    r.player.set_precache_count(1).await.unwrap();
    r.player
        .play_context(ctx(&["a", "b", "c", "d", "e"]), None, Some(false))
        .await
        .unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    // b is fetched ahead by the player itself (it opens the next song
    // early), so nothing more is pre-cached while a plays.
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    assert!(!cached("c"), "only one track ahead");

    r.player.set_precache_count(3).await.unwrap();
    wait_for(&["c", "d"]).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!cached("e"), "three tracks ahead, not four");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repeat_one_replays_the_same_entry() {
    let mut r = rig(&["a", "b"], 0.2, false, PlayerConfig::default()).await;
    r.player.set_repeat(Repeat::One).await.unwrap();
    r.player
        .play_context(ctx(&["a", "b"]), None, Some(false))
        .await
        .unwrap();
    let mut starts = Vec::new();
    while starts.len() < 3 {
        if let TrackingEvent::TrackStarted { track, item_id, .. } =
            next_tracking(&mut r.tracking, |e| matches!(e, TrackingEvent::TrackStarted { .. })).await
        {
            starts.push((track.id, item_id));
        }
    }
    assert!(starts.iter().all(|s| s == &starts[0]), "{starts:?}");
    r.player.set_repeat(Repeat::Off).await.unwrap();
    next_tracking(&mut r.tracking, started("b")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queue_and_position_survive_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("queue.json");
    let cfg = || PlayerConfig {
        persist_path: Some(path.clone()),
        ..Default::default()
    };
    let before;
    {
        let mut r = rig(&["a", "b", "c", "u"], 5.0, true, cfg()).await;
        r.player
            .play_context(ctx(&["a", "b", "c"]), Some("b".into()), Some(false))
            .await
            .unwrap();
        next_tracking(&mut r.tracking, started("b")).await;
        r.player.queue_add(vec!["u".into()], AddAt::End).await.unwrap();
        r.player.set_volume(0.4).await.unwrap();
        r.player.pause().await.unwrap();
        r.player.seek(2_345).await.unwrap();
        r.player.flush().await;
        before = r.player.state().await.unwrap();
    }
    let mut r = rig(&["a", "b", "c", "u"], 5.0, true, cfg()).await;
    let after = r.player.state().await.unwrap();
    assert_eq!(after.status, PlayerStatus::Paused);
    assert_eq!(after.queue, before.queue);
    assert_eq!(after.position_ms, 2_345);
    assert_eq!(after.volume, 0.4);
    assert_eq!(tid(&after.track), "b");
    // Resume continues from the saved position.
    r.player.resume().await.unwrap();
    next_tracking(&mut r.tracking, started("b")).await;
    let s = r.player.state().await.unwrap();
    assert!(s.position_ms >= 2_345, "{}", s.position_ms);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_damaged_queue_file_doesnt_stop_the_player_starting() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("queue.json");
    let cfg = || PlayerConfig { persist_path: Some(path.clone()), ..Default::default() };
    {
        let mut r = rig(&["a", "b", "c"], 0.3, false, cfg()).await;
        r.player.play_context(ctx(&["a", "b", "c"]), Some("b".into()), Some(false)).await.unwrap();
        next_tracking(&mut r.tracking, started("b")).await;
        r.player.pause().await.unwrap();
        r.player.flush().await;
    }
    // Indices past the end and a position far out of range.
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    v["queue"]["order"] = serde_json::json!([9, 0, 0]);
    v["queue"]["pos"] = 40.into();
    std::fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
    let mut r = rig(&["a", "b", "c"], 0.3, false, cfg()).await;
    let s = r.player.state().await.unwrap();
    assert_eq!(tid(&s.track), "b");
    assert_eq!(next_ids(&s), vec!["c"]);
    r.player.resume().await.unwrap();
    next_tracking(&mut r.tracking, ended("c")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn persistence_is_debounced_to_disk_on_changes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("queue.json");
    let r = rig(
        &["a", "b"],
        5.0,
        true,
        PlayerConfig {
            persist_path: Some(path.clone()),
            ..Default::default()
        },
    )
    .await;
    r.player.queue_add(vec!["a".into(), "b".into()], AddAt::End).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !path.exists() {
        assert!(Instant::now() < deadline, "queue file never written");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let p = super::persist::load(&path).unwrap();
    assert_eq!(p.queue.view().current.unwrap().track.id, "a");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_loss_pauses_and_resume_reopens() {
    let mut r = rig(&["a"], 3.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.cap.lose_device();
    next_tracking(&mut r.tracking, |e| matches!(e, TrackingEvent::Paused { .. })).await;
    let s = r.player.state().await.unwrap();
    assert_eq!(s.status, PlayerStatus::Paused);
    let frames = r.cap.len_frames(2);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(r.cap.len_frames(2), frames, "silent after device loss");
    r.player.resume().await.unwrap();
    wait_state(&r.player, |s| s.status == PlayerStatus::Playing).await;
    let deadline = Instant::now() + Duration::from_secs(5);
    while r.cap.len_frames(2) <= frames {
        assert!(Instant::now() < deadline, "no audio after resume");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn audio_flows(r: &Rig) {
    let frames = r.cap.len_frames(2);
    let deadline = Instant::now() + Duration::from_secs(5);
    while r.cap.len_frames(2) <= frames {
        assert!(Instant::now() < deadline, "no audio");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_pauses_and_its_end_plays_on() {
    let mut r = rig(&["a"], 3.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.player.interruption(true, false);
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    r.player.interruption(false, true);
    wait_state(&r.player, |s| s.status == PlayerStatus::Playing).await;
    audio_flows(&r).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_another_app_takes_the_sound_play_works() {
    let mut r = rig(&["a"], 3.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    // A video elsewhere: no word to play on, and the end may never come.
    r.player.interruption(true, false);
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    r.player.interruption(false, false);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(r.player.state().await.unwrap().status, PlayerStatus::Paused, "stays paused without the word");
    r.player.resume().await.unwrap();
    wait_state(&r.player, |s| s.status == PlayerStatus::Playing).await;
    audio_flows(&r).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn headphones_back_dont_overrule_a_pause_by_hand() {
    let mut r = rig(&["a"], 3.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.player.headphones(false);
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    // Played on the speaker, then paused, before the AirPods came back.
    r.player.resume().await.unwrap();
    wait_state(&r.player, |s| s.status == PlayerStatus::Playing).await;
    r.player.pause().await.unwrap();
    r.player.headphones(true);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(r.player.state().await.unwrap().status, PlayerStatus::Paused);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_ending_doesnt_overrule_a_pause_by_hand() {
    let mut r = rig(&["a"], 3.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.player.interruption(true, false);
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    r.player.resume().await.unwrap();
    wait_state(&r.player, |s| s.status == PlayerStatus::Playing).await;
    r.player.pause().await.unwrap();
    r.player.interruption(false, true);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(r.player.state().await.unwrap().status, PlayerStatus::Paused);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_ending_after_the_headphones_left_stays_paused() {
    let mut r = rig(&["a"], 3.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.player.interruption(true, false);
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    r.player.headphones(false);
    r.player.interruption(false, true);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(r.player.state().await.unwrap().status, PlayerStatus::Paused, "not out loud");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_ending_doesnt_play_what_the_headphones_left() {
    let mut r = rig(&["a"], 3.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.player.headphones(false);
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    r.player.interruption(true, false);
    r.player.interruption(false, true);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(r.player.state().await.unwrap().status, PlayerStatus::Paused, "not out loud");
    // The same headphones back still play on.
    r.player.headphones(true);
    wait_state(&r.player, |s| s.status == PlayerStatus::Playing).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_media_services_reset_while_playing_keeps_playing() {
    let mut r = rig(&["a"], 3.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.player.output_stale();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(r.player.state().await.unwrap().status, PlayerStatus::Playing);
    audio_flows(&r).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_output_slow_to_come_up_after_a_route_change_plays_on() {
    let mut r = rig(&["a"], 3.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    // The car connects: the stream resets, and the first open fails.
    r.cap.fail_opens(1);
    r.cap.reset_stream();
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    let s = tokio::time::timeout(Duration::from_secs(5), wait_state(&r.player, |s| s.status == PlayerStatus::Playing)).await;
    assert!(s.is_ok(), "plays on once the output opens");
    audio_flows(&r).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pause_by_hand_while_the_output_comes_up_stays_paused() {
    let mut r = rig(&["a"], 3.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.cap.fail_opens(1);
    r.cap.reset_stream();
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    r.player.pause().await.unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(r.player.state().await.unwrap().status, PlayerStatus::Paused);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_while_the_output_comes_up_stays_paused() {
    let mut r = rig(&["a"], 3.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.cap.fail_opens(1);
    r.cap.reset_stream();
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    r.player.interruption(true, false);
    let opens = r.cap.opens();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(r.player.state().await.unwrap().status, PlayerStatus::Paused, "not out loud during the call");
    assert_eq!(r.cap.opens(), opens, "the retry was called off");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn headphones_leaving_while_the_output_comes_up_stay_paused() {
    let mut r = rig(&["a"], 3.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.cap.fail_opens(1);
    r.cap.reset_stream();
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    r.player.headphones(false);
    let opens = r.cap.opens();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(r.player.state().await.unwrap().status, PlayerStatus::Paused);
    assert_eq!(r.cap.opens(), opens, "the retry was called off");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_reset_starts_the_tries_over_once() {
    let mut r = rig(&["a"], 3.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.cap.fail_opens(100);
    r.cap.reset_stream();
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    // Another reset while the first tries wait: a fresh round, not two.
    tokio::time::sleep(Duration::from_millis(300)).await;
    r.player.resume().await.ok();
    r.cap.reset_stream();
    tokio::time::sleep(Duration::from_millis(7000)).await;
    let tried = 100 - r.cap.fail_opens_left();
    assert!(tried <= 6, "one round after each reset at most, tried {tried}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_reset_without_play_between_doesnt_double_the_tries() {
    let mut r = rig(&["a"], 3.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.cap.fail_opens(100);
    r.cap.reset_stream();
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    // Paused, with retries pending: a reset now isn't a playing stream's.
    r.cap.reset_stream();
    tokio::time::sleep(Duration::from_millis(6500)).await;
    assert_eq!(100 - r.cap.fail_opens_left(), 4, "one round only");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_output_that_never_comes_up_stays_paused_after_three_tries() {
    let mut r = rig(&["a"], 3.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.cap.fail_opens(100);
    let opens = r.cap.opens();
    r.cap.reset_stream();
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    tokio::time::sleep(Duration::from_millis(6500)).await;
    assert_eq!(r.player.state().await.unwrap().status, PlayerStatus::Paused);
    // The reset's own try, then three more, then no more.
    let tried = 100 - r.cap.fail_opens_left();
    assert_eq!(tried, 4, "opens before: {opens}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_paused_song_stays_paused_after_an_interruption() {
    let mut r = rig(&["a"], 3.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.player.pause().await.unwrap();
    r.player.interruption(true, false);
    r.player.interruption(false, true);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(r.player.state().await.unwrap().status, PlayerStatus::Paused);
}

/// The phone's audio session, faked: it refuses the next asks, the way iOS
/// does during a call and for a moment after one.
#[derive(Clone, Default)]
struct FakeSession {
    refuse: Arc<std::sync::atomic::AtomicUsize>,
    asks: Arc<std::sync::atomic::AtomicUsize>,
}

impl FakeSession {
    fn config(&self) -> PlayerConfig {
        let me = self.clone();
        PlayerConfig {
            session: SessionActivate(Arc::new(move || {
                use std::sync::atomic::Ordering::SeqCst;
                me.asks.fetch_add(1, SeqCst);
                let left = me.refuse.load(SeqCst);
                if left > 0 {
                    me.refuse.store(left - 1, SeqCst);
                    return Err(crate::error::AppError::Io("OSStatus 560557684".into()));
                }
                Ok(())
            })),
            ..PlayerConfig::default()
        }
    }
    fn refuse(&self, n: usize) {
        self.refuse.store(n, std::sync::atomic::Ordering::SeqCst);
    }
    fn asks(&self) -> usize {
        self.asks.load(std::sync::atomic::Ordering::SeqCst)
    }
}

fn no_errors(r: &Rig) {
    assert!(r.sink.errors.lock().is_empty(), "{:?}", r.sink.errors.lock());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_route_change_during_a_call_waits_for_its_end() {
    let mut r = rig(&["a"], 4.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.player.interruption(true, false);
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    // The call moves the sound (the car, the earpiece): the stream resets.
    let opens = r.cap.opens();
    r.cap.reset_stream();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(r.cap.opens(), opens, "no reopen while the call holds the sound");
    r.player.interruption(false, true);
    wait_state(&r.player, |s| s.status == PlayerStatus::Playing).await;
    audio_flows(&r).await;
    no_errors(&r);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_song_picked_after_a_call_that_moved_the_sound_plays() {
    let mut r = rig(&["a", "b"], 4.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a", "b"]), None, Some(false)).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.player.interruption(true, false);
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    r.cap.reset_stream();
    tokio::time::sleep(Duration::from_millis(200)).await;
    // The call ends with no word to play on; the user picks a song.
    r.player.interruption(false, false);
    let opens = r.cap.opens();
    r.player.play_context(ctx(&["a", "b"]), Some("b".into()), Some(false)).await.unwrap();
    next_tracking(&mut r.tracking, started("b")).await;
    assert!(r.cap.opens() > opens, "a fresh stream, not the dead one");
    audio_flows(&r).await;
    no_errors(&r);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_song_picked_after_a_call_never_plays_into_the_dead_stream() {
    let session = FakeSession::default();
    let mut r = rig(&["a", "b"], 4.0, true, session.config()).await;
    r.player.play_context(ctx(&["a", "b"]), None, Some(false)).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.player.interruption(true, false);
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    r.player.interruption(false, false);
    let (opens, asks) = (r.cap.opens(), session.asks());
    r.player.play_context(ctx(&["a", "b"]), Some("b".into()), Some(false)).await.unwrap();
    next_tracking(&mut r.tracking, started("b")).await;
    assert!(r.cap.opens() > opens, "a fresh stream, not the dead one");
    assert!(session.asks() > asks, "the sound was asked for again");
    audio_flows(&r).await;
    no_errors(&r);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn play_after_a_long_pause_asks_for_the_sound_again() {
    let session = FakeSession::default();
    let config = PlayerConfig { output_idle_after: Duration::from_millis(50), ..session.config() };
    let mut r = rig(&["a"], 4.0, true, config).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.player.pause().await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !r.cap.is_idle() {
        assert!(Instant::now() < deadline, "never idle");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let asks = session.asks();
    r.player.resume().await.unwrap();
    assert_eq!(session.asks(), asks + 1);
    audio_flows(&r).await;
    // Refused: said plainly, not a song sitting there silent.
    r.player.pause().await.unwrap();
    while !r.cap.is_idle() {
        assert!(Instant::now() < deadline, "never idle");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    session.refuse(1);
    assert_eq!(r.player.resume().await.unwrap_err().message(), NO_SOUND_MESSAGE);
    assert_eq!(r.player.state().await.unwrap().status, PlayerStatus::Paused);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_that_dies_without_a_word_is_opened_again() {
    let config = PlayerConfig { silent_after: Duration::from_millis(400), ..Default::default() };
    let mut r = rig(&["a"], 8.0, true, config).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    let opens = r.cap.opens();
    r.cap.go_silent(1);
    let deadline = Instant::now() + Duration::from_secs(8);
    while r.cap.opens() < opens + 2 {
        assert!(Instant::now() < deadline, "never reopened");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    audio_flows(&r).await;
    assert_eq!(r.player.state().await.unwrap().status, PlayerStatus::Playing);
    no_errors(&r);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_that_stays_dead_says_so_and_stops_trying() {
    let config = PlayerConfig { silent_after: Duration::from_millis(400), ..Default::default() };
    let mut r = rig(&["a"], 8.0, true, config).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.cap.go_silent(100);
    let errs = wait_errors(&r, 1).await;
    assert_eq!(errs[0].message, NO_SOUND_MESSAGE);
    assert_eq!(r.player.state().await.unwrap().status, PlayerStatus::Paused);
    let opens = r.cap.opens();
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert_eq!(r.cap.opens(), opens);
    // Later the output works again: Play plays.
    r.cap.go_silent(0);
    r.player.resume().await.unwrap();
    audio_flows(&r).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_whose_end_never_comes_doesnt_hold_later_route_changes() {
    let mut r = rig(&["a", "b"], 4.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a", "b"]), None, Some(false)).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.player.interruption(true, false);
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    // No end arrives. The user picks a song, then the car connects.
    r.player.play_context(ctx(&["a", "b"]), Some("b".into()), Some(false)).await.unwrap();
    next_tracking(&mut r.tracking, started("b")).await;
    let opens = r.cap.opens();
    r.cap.reset_stream();
    let deadline = Instant::now() + Duration::from_secs(5);
    while r.cap.opens() <= opens {
        assert!(Instant::now() < deadline, "never reopened");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(r.player.state().await.unwrap().status, PlayerStatus::Playing);
    audio_flows(&r).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sound_refused_right_after_a_call_plays_on_after_a_retry() {
    let session = FakeSession::default();
    let mut r = rig(&["a"], 4.0, true, session.config()).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.player.interruption(true, false);
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    r.cap.reset_stream();
    tokio::time::sleep(Duration::from_millis(100)).await;
    session.refuse(1);
    let asks = session.asks();
    r.player.interruption(false, true);
    let s = tokio::time::timeout(Duration::from_secs(5), wait_state(&r.player, |s| s.status == PlayerStatus::Playing)).await;
    assert!(s.is_ok(), "plays on once the session is back");
    assert!(session.asks() >= asks + 2, "asked again");
    audio_flows(&r).await;
    no_errors(&r);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_output_slow_to_open_after_a_call_plays_on() {
    let mut r = rig(&["a"], 4.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.player.interruption(true, false);
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    r.cap.reset_stream();
    tokio::time::sleep(Duration::from_millis(100)).await;
    r.cap.fail_opens(1);
    r.player.interruption(false, true);
    let s = tokio::time::timeout(Duration::from_secs(5), wait_state(&r.player, |s| s.status == PlayerStatus::Playing)).await;
    assert!(s.is_ok(), "plays on once the output opens");
    audio_flows(&r).await;
    no_errors(&r);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sound_that_never_comes_back_after_a_call_says_so_plainly() {
    let session = FakeSession::default();
    let mut r = rig(&["a"], 4.0, true, session.config()).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.player.interruption(true, false);
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    session.refuse(100);
    let asks = session.asks();
    r.player.interruption(false, true);
    let deadline = Instant::now() + Duration::from_secs(15);
    while r.sink.errors.lock().is_empty() {
        assert!(Instant::now() < deadline, "never said");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(r.player.state().await.unwrap().status, PlayerStatus::Paused);
    // The end's own try, then three more, then no more.
    assert_eq!(session.asks() - asks, 4);
    let errs = r.sink.errors.lock().clone();
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert_eq!(errs[0].message, NO_SOUND_MESSAGE);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_call_while_the_sound_comes_back_calls_off_the_tries() {
    let session = FakeSession::default();
    let mut r = rig(&["a"], 4.0, true, session.config()).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.player.interruption(true, false);
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    session.refuse(100);
    r.player.interruption(false, true);
    tokio::time::sleep(Duration::from_millis(200)).await;
    r.player.interruption(true, false);
    // Let the call's begin land, then see that nothing asks any more.
    r.player.state().await.unwrap();
    let asks = session.asks();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(session.asks(), asks, "the tries were called off");
    assert_eq!(r.player.state().await.unwrap().status, PlayerStatus::Paused);
    no_errors(&r);
    // Its end plays on.
    session.refuse(0);
    r.player.interruption(false, true);
    wait_state(&r.player, |s| s.status == PlayerStatus::Playing).await;
    audio_flows(&r).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn play_when_the_sound_is_refused_says_so_plainly() {
    let session = FakeSession::default();
    let mut r = rig(&["a"], 4.0, true, session.config()).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    // Another app's video: its end gives no word to play on.
    r.player.interruption(true, false);
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    r.player.interruption(false, false);
    session.refuse(1);
    let e = r.player.resume().await.unwrap_err();
    assert_eq!(e.message(), NO_SOUND_MESSAGE);
    let errs = r.sink.errors.lock().clone();
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert_eq!(errs[0].message, NO_SOUND_MESSAGE);
    assert_eq!(r.player.state().await.unwrap().status, PlayerStatus::Paused);
    // The next Play works.
    r.player.resume().await.unwrap();
    wait_state(&r.player, |s| s.status == PlayerStatus::Playing).await;
    audio_flows(&r).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_output_that_wont_open_on_load_says_so_plainly() {
    let r = rig(&["a"], 4.0, true, PlayerConfig::default()).await;
    r.cap.fail_opens(1);
    let e = r.player.play_context(ctx(&["a"]), None, None).await.unwrap_err();
    assert_eq!(e.message(), NO_SOUND_MESSAGE, "the reply is plain too");
    let errs = r.sink.errors.lock().clone();
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert_eq!(errs[0].message, NO_SOUND_MESSAGE);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paused_output_goes_idle_and_play_wakes_it() {
    let cfg = PlayerConfig {
        output_idle_after: Duration::from_millis(100),
        ..PlayerConfig::default()
    };
    let mut r = rig(&["a"], 3.0, true, cfg).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    // Playing: the stream keeps pulling well past the idle delay.
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(!r.cap.is_idle(), "idle while playing");
    r.player.pause().await.unwrap();
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !r.cap.is_idle() {
        assert!(Instant::now() < deadline, "output still pulling while paused");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Paused: no position events either.
    let positions = r.sink.positions.lock().len();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(r.sink.positions.lock().len(), positions, "position ticks while paused");
    let frames = r.cap.len_frames(2);
    r.player.resume().await.unwrap();
    wait_state(&r.player, |s| s.status == PlayerStatus::Playing).await;
    assert!(!r.cap.is_idle());
    let deadline = Instant::now() + Duration::from_secs(5);
    while r.cap.len_frames(2) <= frames {
        assert!(Instant::now() < deadline, "no audio after resume");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[test]
fn position_tick_runs_only_while_playing() {
    use crate::audio::player::ticks_in;
    assert!(ticks_in(PlayerStatus::Playing));
    assert!(ticks_in(PlayerStatus::Buffering));
    assert!(!ticks_in(PlayerStatus::Paused));
    assert!(!ticks_in(PlayerStatus::Idle));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn position_events_flow_while_playing_and_volume_state_updates() {
    // Progress comes once a second of position ticks; the track is long
    // enough that it is still playing however slowly the ticks run.
    let mut r = rig(&["a"], 30.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    while r.sink.positions.lock().len() < 3 {
        assert!(Instant::now() < deadline, "no position events");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let pos = r.sink.positions.lock().clone();
    assert!(pos.iter().all(|p| p.duration_ms == 30_000));
    assert!(pos.last().unwrap().buffered_ms >= pos.last().unwrap().position_ms);
    r.player.set_volume(0.25).await.unwrap();
    r.player.set_muted(true).await.unwrap();
    let s = r.player.state().await.unwrap();
    assert_eq!(s.volume, 0.25);
    assert!(s.muted);
    next_tracking(&mut r.tracking, |e| matches!(e, TrackingEvent::Progress { .. })).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jump_and_remove_via_item_ids() {
    let mut r = rig(&["a", "b", "c", "d"], 3.0, true, PlayerConfig::default()).await;
    r.player
        .play_context(ctx(&["a", "b", "c", "d"]), None, Some(false))
        .await
        .unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    let s = r.player.state().await.unwrap();
    let b = s.queue.next_up[0].item_id.clone();
    let d = s.queue.next_up[2].item_id.clone();
    r.player.queue_remove(b).await.unwrap();
    r.player.queue_jump(d).await.unwrap();
    next_tracking(&mut r.tracking, started("d")).await;
    let s = r.player.state().await.unwrap();
    assert!(s.queue.next_up.is_empty());
    assert!(r.player.queue_jump("missing".into()).await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shuffle_play_starts_with_a_shuffled_context() {
    let ids = ["a", "b", "c", "d", "e", "f"];
    let mut r = rig(&ids, 3.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&ids), None, Some(true)).await.unwrap();
    next_tracking(&mut r.tracking, |e| matches!(e, TrackingEvent::TrackStarted { .. })).await;
    let s = r.player.state().await.unwrap();
    assert!(s.shuffle);
    let mut all: Vec<String> = s.queue.next_up.iter().map(|i| i.track.id.clone()).collect();
    all.push(tid(&s.track));
    all.sort();
    assert_eq!(all, ids.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    r.player.set_shuffle(false).await.unwrap();
    let s = r.player.state().await.unwrap();
    let cur = tid(&s.track);
    let idx = ids.iter().position(|i| *i == cur).unwrap();
    let up: Vec<String> = s.queue.next_up.iter().map(|i| i.track.id.clone()).collect();
    assert_eq!(up, ids[idx + 1..].iter().map(|s| s.to_string()).collect::<Vec<_>>());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shuffle_play_skips_hidden_songs_and_artists_but_not_the_picked_one() {
    let ids = ["a", "b", "c", "d", "e", "f"];
    let mut r = rig(&ids, 3.0, true, PlayerConfig::default()).await;
    let mut hidden = crate::hidden::HiddenSet::default();
    hidden.tracks.insert("c".into());
    hidden.tracks.insert("e".into());
    *r.resolver.hidden.lock() = Some(Arc::new(hidden));
    // Picked directly: "c" plays, the other hidden one is left out.
    r.player.play_context(ctx(&ids), Some("c".into()), Some(true)).await.unwrap();
    next_tracking(&mut r.tracking, |e| matches!(e, TrackingEvent::TrackStarted { .. })).await;
    let s = r.player.state().await.unwrap();
    assert_eq!(tid(&s.track), "c");
    let mut all: Vec<String> = s.queue.next_up.iter().map(|i| i.track.id.clone()).collect();
    all.sort();
    assert_eq!(all, ["a", "b", "d", "f"]);
    // In order (no shuffle), everything plays as listed.
    r.player.play_context(ctx(&ids), None, Some(false)).await.unwrap();
    let s = r.player.state().await.unwrap();
    assert_eq!(s.queue.next_up.len(), 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hidden_songs_stay_out_whenever_shuffle_is_on() {
    let ids = ["a", "b", "c", "d", "e", "f"];
    let r = rig(&ids, 3.0, true, PlayerConfig::default()).await;
    let mut hidden = crate::hidden::HiddenSet::default();
    hidden.tracks.insert("c".into());
    hidden.tracks.insert("e".into());
    *r.resolver.hidden.lock() = Some(Arc::new(hidden));
    let pl = PlayContext { kind: ContextKind::Playlist, id: Some("pl".into()), track_ids: Some(ids.iter().map(|s| s.to_string()).collect()) };
    // The playlist's stored shuffle choice is on; Play passes none.
    r.player.set_context_shuffle("pl".into(), true).await.unwrap();
    r.player.play_context(pl.clone(), Some("a".into()), None).await.unwrap();
    let s = r.player.state().await.unwrap();
    assert!(s.shuffle);
    assert!(s.queue.next_up.iter().all(|i| i.track.id != "c" && i.track.id != "e"), "{:?}", next_ids(&s));
    // Shuffle turned on while it plays in order.
    r.player.play_context(pl, Some("a".into()), Some(false)).await.unwrap();
    assert_eq!(r.player.state().await.unwrap().queue.next_up.len(), 5);
    r.player.set_shuffle(true).await.unwrap();
    let s = r.player.state().await.unwrap();
    assert_eq!(s.queue.next_up.len(), 3, "{:?}", next_ids(&s));
}

/// A crash never runs the exit flush: the queue file as it was a moment
/// after the last change must be enough to restore the queue and position.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crash_without_flush_restores_queue_and_position() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("queue.json");
    let mut r = rig(
        &["a", "b", "c"],
        5.0,
        true,
        PlayerConfig {
            persist_path: Some(live.clone()),
            ..Default::default()
        },
    )
    .await;
    r.player
        .play_context(ctx(&["a", "b", "c"]), Some("b".into()), Some(false))
        .await
        .unwrap();
    next_tracking(&mut r.tracking, started("b")).await;
    r.player.pause().await.unwrap();
    r.player.seek(1_500).await.unwrap();
    // Wait for the debounced write, then take the file as a crash leaves it.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(p) = super::persist::load(&live)
            && p.position_ms == 1_500
        {
            break;
        }
        assert!(Instant::now() < deadline, "position never persisted");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let crashed = dir.path().join("after-crash.json");
    std::fs::copy(&live, &crashed).unwrap();
    let r2 = rig(
        &["a", "b", "c"],
        5.0,
        true,
        PlayerConfig {
            persist_path: Some(crashed),
            ..Default::default()
        },
    )
    .await;
    let s = r2.player.state().await.unwrap();
    assert_eq!(s.status, PlayerStatus::Paused);
    assert_eq!(tid(&s.track), "b");
    assert_eq!(s.position_ms, 1_500);
    assert_eq!(s.queue.next_up.len(), 1);
}

fn album(id: &str, ids: &[&str]) -> PlayContext {
    PlayContext {
        kind: ContextKind::Album,
        id: Some(id.into()),
        track_ids: Some(ids.iter().map(|s| s.to_string()).collect()),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn previous_at_exactly_3s_restarts_and_keeps_repeat_one() {
    let mut r = rig(&["a", "b", "c"], 5.0, true, PlayerConfig::default()).await;
    r.player
        .play_context(ctx(&["a", "b", "c"]), Some("b".into()), Some(false))
        .await
        .unwrap();
    next_tracking(&mut r.tracking, started("b")).await;
    r.player.set_repeat(Repeat::One).await.unwrap();
    r.player.pause().await.unwrap();
    r.player.seek(3_000).await.unwrap();
    r.player.previous().await.unwrap();
    let s = r.player.state().await.unwrap();
    assert_eq!(tid(&s.track), "b");
    assert_eq!(s.position_ms, 0);
    assert_eq!(s.repeat, Repeat::One, "a late Previous keeps repeat-one");
    // Now under 3 s: back to "a", and repeat-one drops to repeat-all.
    r.player.previous().await.unwrap();
    let s = wait_state(&r.player, |s| tid(&s.track) == "a").await;
    assert_eq!(s.repeat, Repeat::All);
    // First track, early Previous: restarts.
    r.player.previous().await.unwrap();
    let s = r.player.state().await.unwrap();
    assert_eq!(tid(&s.track), "a");
    assert_eq!(s.position_ms, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn previous_on_a_queued_song_drops_it() {
    let mut r = rig(&["a", "b", "u"], 5.0, true, PlayerConfig::default()).await;
    r.player
        .play_context(ctx(&["a", "b"]), None, Some(false))
        .await
        .unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.player.queue_add(vec!["u".into()], AddAt::End).await.unwrap();
    r.player.next().await.unwrap();
    next_tracking(&mut r.tracking, started("u")).await;
    r.player.previous().await.unwrap();
    let s = wait_state(&r.player, |s| tid(&s.track) == "a").await;
    assert!(s.queue.user_queue.is_empty());
    assert_eq!(s.queue.next_up.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn next_in_repeat_one_drops_to_repeat_all() {
    let mut r = rig(&["a", "b"], 5.0, true, PlayerConfig::default()).await;
    r.player
        .play_context(ctx(&["a", "b"]), None, Some(false))
        .await
        .unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.player.set_repeat(Repeat::One).await.unwrap();
    r.player.next().await.unwrap();
    let s = wait_state(&r.player, |s| tid(&s.track) == "b").await;
    assert_eq!(s.repeat, Repeat::All);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn context_end_rewinds_to_the_first_track_paused() {
    let mut r = rig(&["a", "b", "c"], 0.2, false, PlayerConfig::default()).await;
    r.player
        .play_context(ctx(&["a", "b", "c"]), Some("b".into()), Some(false))
        .await
        .unwrap();
    next_tracking(&mut r.tracking, ended("c")).await;
    let s = wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    assert_eq!(tid(&s.track), "a");
    assert_eq!(s.position_ms, 0);
    let up: Vec<String> = s.queue.next_up.iter().map(|i| i.track.id.clone()).collect();
    assert_eq!(up, vec!["b", "c"]);
    // Play starts the context from the top.
    r.player.resume().await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_context_resumes_where_it_was_left_even_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("queue.json");
    let cfg = || PlayerConfig {
        persist_path: Some(path.clone()),
        ..Default::default()
    };
    let ids = ["a", "b", "c", "x"];
    {
        let mut r = rig(&ids, 5.0, true, cfg()).await;
        r.player
            .play_context(album("al", &["a", "b", "c"]), Some("b".into()), None)
            .await
            .unwrap();
        next_tracking(&mut r.tracking, started("b")).await;
        r.player.pause().await.unwrap();
        r.player.seek(2_000).await.unwrap();
        // Something else plays, then the app quits.
        r.player
            .play_context(album("other", &["x"]), None, None)
            .await
            .unwrap();
        next_tracking(&mut r.tracking, started("x")).await;
        r.player.flush().await;
    }
    let mut r = rig(&ids, 5.0, true, cfg()).await;
    r.player
        .play_context(album("al", &["a", "b", "c"]), None, None)
        .await
        .unwrap();
    next_tracking(&mut r.tracking, started("b")).await;
    let s = r.player.state().await.unwrap();
    assert!(s.position_ms >= 2_000, "{}", s.position_ms);
    // A context never played before starts at track 1.
    r.player
        .play_context(album("fresh", &["c", "a"]), None, None)
        .await
        .unwrap();
    next_tracking(&mut r.tracking, started("c")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shuffle_is_per_context_and_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("queue.json");
    let cfg = || PlayerConfig {
        persist_path: Some(path.clone()),
        ..Default::default()
    };
    let ids = ["a", "b", "c", "d"];
    {
        let mut r = rig(&ids, 5.0, true, cfg()).await;
        r.player
            .play_context(album("one", &["a", "b"]), None, None)
            .await
            .unwrap();
        next_tracking(&mut r.tracking, started("a")).await;
        // Set for a context that isn't playing: nothing changes now.
        r.player.set_context_shuffle("two".into(), true).await.unwrap();
        let s = r.player.state().await.unwrap();
        assert!(!s.shuffle);
        assert_eq!(s.shuffled_contexts, vec!["two".to_string()]);
        r.player.flush().await;
    }
    let mut r = rig(&ids, 5.0, true, cfg()).await;
    assert_eq!(
        r.player.state().await.unwrap().shuffled_contexts,
        vec!["two".to_string()]
    );
    r.player
        .play_context(album("two", &["c", "d"]), None, None)
        .await
        .unwrap();
    next_tracking(&mut r.tracking, |e| matches!(e, TrackingEvent::TrackStarted { .. })).await;
    assert!(r.player.state().await.unwrap().shuffle);
    // The playing context's toggle applies now and is remembered.
    r.player.set_context_shuffle("two".into(), false).await.unwrap();
    let s = r.player.state().await.unwrap();
    assert!(!s.shuffle);
    assert!(s.shuffled_contexts.is_empty());
    r.player
        .play_context(album("one", &["a", "b"]), Some("a".into()), None)
        .await
        .unwrap();
    assert!(!r.player.state().await.unwrap().shuffle);
}

// ---------------------------------------------------------------- output devices

fn devices(r: &Rig) {
    let dev = |id: &str, name: &str, default: bool| OutputDevice {
        id: id.into(),
        name: name.into(),
        is_default: default,
    };
    r.cap.set_devices(vec![
        dev("spk", "Speakers", true),
        dev("usb", "USB DAC", false),
    ]);
}

/// Waits until playback has moved past `ms` (audio is flowing).
async fn wait_position_past(r: &Rig, ms: u64) -> u64 {
    wait_state(&r.player, |s| s.status == PlayerStatus::Playing && s.position_ms > ms)
        .await
        .position_ms
}

/// A device whose open hangs until the test lets it go (a DAC pulled out
/// in the middle of opening).
struct Hanging {
    inner: CaptureOutput,
    go: Arc<(Mutex<bool>, parking_lot::Condvar)>,
}

impl super::output::AudioOutput for Hanging {
    fn open(
        &mut self,
        renderer: Arc<dyn super::output::Renderer>,
        on_event: super::output::OutputCallback,
    ) -> crate::error::AppResult<OutputFormat> {
        let (lock, cv) = &*self.go;
        let mut go = lock.lock();
        while !*go {
            cv.wait(&mut go);
        }
        drop(go);
        self.inner.open(renderer, on_event)
    }
    fn close(&mut self) {
        self.inner.close();
    }
    fn is_open(&self) -> bool {
        self.inner.is_open()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_device_that_hangs_on_open_doesnt_freeze_the_player() {
    let go = Arc::new((Mutex::new(false), parking_lot::Condvar::new()));
    let g = go.clone();
    let config = PlayerConfig {
        engine: EngineConfig { device_timeout: Duration::from_millis(300), ..Default::default() },
        ..Default::default()
    };
    let mut r = rig_with(&["a"], 0.3, config, move |out| Box::new(Hanging { inner: out, go: g })).await;
    let t0 = Instant::now();
    let err = r.player.play_context(ctx(&["a"]), None, None).await.unwrap_err();
    assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
    assert_eq!(err.kind(), "io");
    // Still answering while the device is stuck.
    let s = r.player.state().await.unwrap();
    assert_eq!(tid(&s.track), "a");
    assert!(r.player.output_state().await.is_ok());
    // The device comes back: play works again.
    *go.0.lock() = true;
    go.1.notify_all();
    let deadline = Instant::now() + Duration::from_secs(15);
    while r.player.resume().await.is_err() {
        assert!(Instant::now() < deadline, "the device never came back");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    next_tracking(&mut r.tracking, ended("a")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn output_devices_are_listed_with_the_default_current() {
    let r = rig(&["a"], 1.0, true, PlayerConfig::default()).await;
    devices(&r);
    let s = r.player.output_state().await.unwrap();
    assert_eq!(s.devices.len(), 2);
    assert_eq!(s.selected, None);
    assert_eq!(s.current.unwrap().id, "spk");
    let err = r.player.select_output(Some("nope".into())).await.unwrap_err();
    assert!(matches!(err, crate::error::AppError::NotFound(_)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn switching_output_mid_track_keeps_position_and_play_state() {
    let mut r = rig(&["a"], 4.0, true, PlayerConfig::default()).await;
    devices(&r);
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    let before = wait_position_past(&r, 500).await;
    assert_eq!(r.cap.opened_id().as_deref(), Some("spk"));

    let s = r.player.select_output(Some("usb".into())).await.unwrap();
    assert_eq!(s.selected.as_deref(), Some("usb"));
    assert_eq!(s.current.as_ref().unwrap().id, "usb");
    assert_eq!(r.cap.opened_id().as_deref(), Some("usb"));
    assert_eq!(r.cap.opens(), 2);
    let now = r.player.state().await.unwrap();
    assert_eq!(now.status, PlayerStatus::Playing);
    assert!(now.position_ms >= before, "position went back: {} < {before}", now.position_ms);
    assert!(now.position_ms < before + 1_000, "position jumped: {}", now.position_ms);
    // And it plays on from there.
    wait_position_past(&r, now.position_ms + 200).await;
    assert!(r.sink.outputs.lock().iter().any(|o| o.selected.as_deref() == Some("usb")));
    assert!(r.sink.lost.lock().is_empty());

    // Paused: switching keeps it paused.
    r.player.pause().await.unwrap();
    r.player.select_output(None).await.unwrap();
    assert_eq!(r.cap.opened_id().as_deref(), Some("spk"));
    assert_eq!(r.player.state().await.unwrap().status, PlayerStatus::Paused);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chosen_output_unplugged_falls_back_to_the_default_with_a_notice() {
    let mut r = rig(&["a"], 4.0, true, PlayerConfig::default()).await;
    devices(&r);
    r.player.select_output(Some("usb".into())).await.unwrap();
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    assert_eq!(r.cap.opened_id().as_deref(), Some("usb"));
    let at = wait_position_past(&r, 300).await;

    r.cap.remove_device("usb");
    next_tracking(&mut r.tracking, |e| matches!(e, TrackingEvent::Paused { .. })).await;
    let s = wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    assert!(s.position_ms >= at);
    let deadline = Instant::now() + Duration::from_secs(5);
    while r.sink.lost.lock().is_empty() {
        assert!(Instant::now() < deadline, "no output://lost");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(r.sink.lost.lock().clone(), vec!["USB DAC".to_string()]);
    let o = r.player.output_state().await.unwrap();
    assert_eq!(o.selected, None);
    assert_eq!(o.current.unwrap().id, "spk");

    // Play resumes on the system default.
    r.player.resume().await.unwrap();
    wait_position_past(&r, s.position_ms + 100).await;
    assert_eq!(r.cap.opened_id().as_deref(), Some("spk"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn system_default_changes_are_followed_without_stopping() {
    let mut r = rig(&["a"], 4.0, true, PlayerConfig::default()).await;
    devices(&r);
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    let before = wait_position_past(&r, 300).await;
    r.cap.set_default("usb");
    let deadline = Instant::now() + Duration::from_secs(5);
    while r.cap.opens() < 2 {
        assert!(Instant::now() < deadline, "never reopened");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(r.cap.opened_id().as_deref(), Some("usb"));
    let p = wait_position_past(&r, before + 100).await;
    assert!(p < before + 2_000);
    assert!(r.sink.lost.lock().is_empty());
    assert_eq!(r.player.state().await.unwrap().status, PlayerStatus::Playing);
    // A chosen device ignores default changes.
    r.player.select_output(Some("spk".into())).await.unwrap();
    let opens = r.cap.opens();
    r.cap.set_default("spk");
    r.cap.set_default("usb");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(r.cap.opens(), opens);
    assert_eq!(r.cap.opened_id().as_deref(), Some("spk"));
}

// ------------------------------------------------------------ A-B loop

fn ab(a_ms: u64, b_ms: u64) -> Option<AbLoop> {
    Some(AbLoop { a_ms, b_ms })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ab_loop_wraps_in_the_core_and_points_are_checked() {
    let mut r = rig(&["a", "b"], 2.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a", "b"]), None, Some(false)).await.unwrap();
    // B before A swaps them.
    r.player.set_ab_loop(ab(1_200, 100)).await.unwrap();
    let s = r.player.state().await.unwrap();
    assert_eq!(s.ab_loop, ab(100, 1_200));
    // Under 1 s apart is refused and leaves the loop alone.
    assert!(r.player.set_ab_loop(ab(300, 1_000)).await.is_err());
    assert_eq!(r.player.state().await.unwrap().ab_loop, ab(100, 1_200));
    next_tracking(&mut r.tracking, started("a")).await;

    // The captured output is A..B over and over, with no gap.
    let all = concat(&r, &["a"]);
    let f = |ms: usize| ms * RATE as usize / 1000 * 2;
    let mut want = all[..f(1_200)].to_vec();
    for _ in 0..2 {
        want.extend_from_slice(&all[f(100)..f(1_200)]);
    }
    let got = settled_samples(&r.cap, want.len()).await;
    assert_eq!(&got[..want.len()], &want[..]);
    let s = r.player.state().await.unwrap();
    assert_eq!(tid(&s.track), "a");
    assert!(s.position_ms <= 1_200, "position {}", s.position_ms);

    // A seek inside the span keeps it; outside clears it.
    r.player.seek(600).await.unwrap();
    assert_eq!(r.player.state().await.unwrap().ab_loop, ab(100, 1_200));
    r.player.seek(1_500).await.unwrap();
    assert_eq!(r.player.state().await.unwrap().ab_loop, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ab_loop_clears_on_track_change_and_on_request() {
    let mut r = rig(&["a", "b"], 3.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a", "b"]), None, Some(false)).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.player.set_ab_loop(ab(0, 2_000)).await.unwrap();
    r.player.set_ab_loop(None).await.unwrap();
    assert_eq!(r.player.state().await.unwrap().ab_loop, None);
    r.player.set_ab_loop(ab(0, 2_000)).await.unwrap();
    r.player.next().await.unwrap();
    let s = wait_state(&r.player, |s| tid(&s.track) == "b").await;
    assert_eq!(s.ab_loop, None);
    // Pausing and resuming the same track keeps it.
    next_tracking(&mut r.tracking, started("b")).await;
    r.player.set_ab_loop(ab(500, 2_500)).await.unwrap();
    r.player.pause().await.unwrap();
    r.player.resume().await.unwrap();
    assert_eq!(r.player.state().await.unwrap().ab_loop, ab(500, 2_500));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn context_and_jump_can_start_at_a_position_paused() {
    let r = rig(&["a", "b", "c"], 3.0, true, PlayerConfig::default()).await;
    r.player
        .play_context_at(ctx(&["a", "b", "c"]), Some("b".into()), 1_500, false)
        .await
        .unwrap();
    let s = r.player.state().await.unwrap();
    assert_eq!(s.status, PlayerStatus::Paused);
    assert_eq!(tid(&s.track), "b");
    assert_eq!(s.position_ms, 1_500);
    let c = s.queue.next_up[0].item_id.clone();
    r.player.queue_jump_at(c, 1_000, false).await.unwrap();
    let s = r.player.state().await.unwrap();
    assert_eq!((tid(&s.track), s.status, s.position_ms), ("c".to_string(), PlayerStatus::Paused, 1_000));
    assert!(r.player.queue_jump_at("missing".into(), 0, true).await.is_err());
}

fn is_offline_refusal(e: &crate::error::AppError) -> bool {
    matches!(e, crate::error::AppError::Invalid(m) if m == crate::audio::player::OFFLINE_NOTHING_PLAYS)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn offline_play_leaves_out_songs_that_need_the_server() {
    let r = rig(&["a", "b", "c", "d"], 0.2, false, PlayerConfig::default()).await;
    *r.resolver.playable.lock() = Some(["a", "c"].iter().map(|s| s.to_string()).collect());
    // Clicking a song that can't play starts at the next one that can.
    r.player
        .play_context(ctx(&["a", "b", "c", "d"]), Some("b".into()), Some(false))
        .await
        .unwrap();
    let s = r.player.state().await.unwrap();
    assert_eq!(tid(&s.track), "c");
    let upcoming: Vec<String> = s.queue.next_up.iter().map(|i| i.track.id.clone()).collect();
    assert!(!upcoming.iter().any(|id| id == "b" || id == "d"), "{upcoming:?}");
    assert_eq!(*r.resolver.left_out.lock(), vec![2]);
    // Asking only for songs that can't play is refused with a reason.
    let e = r.player.queue_add(vec!["d".into()], AddAt::End).await.unwrap_err();
    assert!(is_offline_refusal(&e), "{e}");
    let e = r.player.play_context(ctx(&["b", "d"]), None, Some(false)).await.unwrap_err();
    assert!(is_offline_refusal(&e), "{e}");
    // Back online: everything plays again.
    *r.resolver.playable.lock() = None;
    r.player
        .play_context(ctx(&["a", "b", "c", "d"]), Some("b".into()), Some(false))
        .await
        .unwrap();
    assert_eq!(tid(&r.player.state().await.unwrap().track), "b");
}

#[test]
fn playable_part_wraps_round_to_find_a_start() {
    use crate::audio::player::playable_part;
    let tracks: Vec<Track> = ["a", "b", "c"].iter().map(|id| track(id, "A", &format!("/p/{id}"))).collect();
    let ok: std::collections::HashSet<String> = ["a"].iter().map(|s| s.to_string()).collect();
    assert_eq!(playable_part(&tracks, Some("c"), &ok), (Some("a".into()), 2));
    assert_eq!(playable_part(&tracks, Some("a"), &ok), (Some("a".into()), 2));
    assert_eq!(playable_part(&tracks, None, &ok), (None, 2));
}

fn radio(ids: &[&str]) -> PlayContext {
    PlayContext {
        kind: ContextKind::Radio,
        id: Some("track:a".into()),
        track_ids: Some(ids.iter().map(|s| s.to_string()).collect()),
    }
}

fn next_ids(s: &PlayerState) -> Vec<String> {
    s.queue.next_up.iter().map(|i| i.track.id.clone()).collect()
}

#[tokio::test]
async fn radio_refills_when_it_runs_low_without_repeats() {
    let r = rig(&["a", "b", "c", "d", "e", "f", "g", "h"], 30.0, true, PlayerConfig::default()).await;
    *r.resolver.more_batches.lock() = vec![vec!["d".into(), "e".into(), "f".into(), "g".into(), "h".into()]];
    r.player.play_context(radio(&["a", "b", "c"]), None, Some(false)).await.unwrap();
    let s = wait_state(&r.player, |s| s.queue.next_up.len() == 7).await;
    assert_eq!(next_ids(&s), vec!["b", "c", "d", "e", "f", "g", "h"]);
    let calls = r.resolver.more_calls.lock().clone();
    assert_eq!(calls.len(), 1, "one refill at a time");
    assert_eq!(calls[0].kind, ContextKind::Radio);
    assert_eq!(calls[0].id.as_deref(), Some("track:a"));
    assert_eq!(calls[0].n, super::player::REFILL_BATCH);
    for id in ["a", "b", "c"] {
        assert!(calls[0].avoid.iter().any(|x| x == id), "queued songs are avoided: {:?}", calls[0].avoid);
    }
}

#[tokio::test]
async fn a_radio_that_finds_nothing_is_not_asked_again() {
    let r = rig(&["a", "b"], 30.0, true, PlayerConfig::default()).await;
    r.player.play_context(radio(&["a", "b"]), None, Some(false)).await.unwrap();
    wait_state(&r.player, |_| !r.resolver.more_calls.lock().is_empty()).await;
    r.player.next().await.unwrap();
    wait_state(&r.player, |s| tid(&s.track) == "b").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(r.resolver.more_calls.lock().len(), 1);
}

#[tokio::test]
async fn similar_music_follows_the_last_song_when_keep_playing_is_on() {
    let r = rig(&["a", "b", "c", "d"], 30.0, true, PlayerConfig::default()).await;
    *r.resolver.more_batches.lock() = vec![vec!["c".into(), "d".into()]];
    r.player.play_context(ctx(&["a", "b"]), None, Some(false)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(r.resolver.more_calls.lock().is_empty(), "not before the last song");
    r.player.next().await.unwrap();
    let s = wait_state(&r.player, |s| s.queue.next_up.len() == 2).await;
    assert_eq!(next_ids(&s), vec!["c", "d"]);
    assert!(s.queue.next_up.iter().all(|i| i.source == super::queue::ItemSource::Autoplay));
    let calls = r.resolver.more_calls.lock().clone();
    assert_eq!(calls[0].kind, ContextKind::Tracks);
    assert_eq!(calls[0].seed_ids, vec!["a".to_string(), "b".to_string()], "the songs that played are the seed");
}

#[tokio::test]
async fn next_on_the_last_song_waits_for_similar_music_being_found() {
    let r = rig(&["a", "b", "c", "d"], 30.0, true, PlayerConfig::default()).await;
    *r.resolver.more_batches.lock() = vec![vec!["c".into(), "d".into()]];
    *r.resolver.slow_more.lock() = Some(Duration::from_millis(300));
    r.player.play_context(ctx(&["a", "b"]), Some("b".into()), Some(false)).await.unwrap();
    wait_state(&r.player, |_| !r.resolver.more_calls.lock().is_empty()).await;
    // Next before the answer: no rewind to the first song.
    r.player.next().await.unwrap();
    let s = r.player.state().await.unwrap();
    assert_ne!(tid(&s.track), "a", "the context isn't rewound while songs are found");
    let s = wait_state(&r.player, |s| tid(&s.track) == "c" && s.status == super::events::PlayerStatus::Playing).await;
    assert_eq!(next_ids(&s), vec!["d"]);
}

#[tokio::test]
async fn a_failed_similar_music_lookup_is_tried_again() {
    let r = rig(&["a", "b", "c", "d"], 30.0, true, PlayerConfig::default()).await;
    *r.resolver.more_batches.lock() = vec![vec!["c".into(), "d".into()]];
    r.resolver.more_fails.store(1, std::sync::atomic::Ordering::SeqCst);
    r.player.play_context(ctx(&["a", "b"]), Some("b".into()), Some(false)).await.unwrap();
    wait_state(&r.player, |_| !r.resolver.more_calls.lock().is_empty()).await;
    // One network blip: the lookup is tried again, not given up on.
    let s = wait_state(&r.player, |s| s.queue.next_up.len() == 2).await;
    assert_eq!(next_ids(&s), vec!["c", "d"]);
    assert_eq!(r.resolver.more_calls.lock().len(), 2);
}

#[tokio::test]
async fn a_late_refill_for_a_context_left_lets_the_new_one_refill() {
    let r = rig(&["a", "b", "c", "d", "e"], 30.0, true, PlayerConfig::default()).await;
    *r.resolver.more_batches.lock() = vec![vec!["d".into()], vec!["e".into()]];
    *r.resolver.slow_more.lock() = Some(Duration::from_millis(300));
    r.player.play_context(radio(&["a"]), None, Some(false)).await.unwrap();
    wait_state(&r.player, |_| !r.resolver.more_calls.lock().is_empty()).await;
    // A one-song context while the radio's refill is out.
    r.player.play_context(ctx(&["c"]), None, Some(false)).await.unwrap();
    let s = wait_state(&r.player, |s| tid(&s.track) == "c" && s.queue.next_up.len() == 1).await;
    assert_eq!(next_ids(&s), vec!["e"]);
}

#[tokio::test]
async fn stop_at_the_end_asks_for_nothing() {
    let r = rig(&["a", "b"], 30.0, true, PlayerConfig { autoplay: false, ..Default::default() }).await;
    r.player.play_context(ctx(&["a", "b"]), Some("b".into()), Some(false)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(r.resolver.more_calls.lock().is_empty());
    // Turning it on while the last song plays asks at once.
    r.player.set_autoplay(true).await.unwrap();
    wait_state(&r.player, |_| !r.resolver.more_calls.lock().is_empty()).await;
    // Repeat on: the context loops, nothing is added.
    let r = rig(&["a", "b"], 30.0, true, PlayerConfig::default()).await;
    r.player.set_repeat(Repeat::All).await.unwrap();
    r.player.play_context(ctx(&["a", "b"]), Some("b".into()), Some(false)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(r.resolver.more_calls.lock().is_empty());
}

fn playlist(id: &str, ids: &[&str]) -> PlayContext {
    PlayContext {
        kind: ContextKind::Playlist,
        id: Some(id.into()),
        track_ids: Some(ids.iter().map(|s| s.to_string()).collect()),
    }
}

fn is_smart(i: &super::queue::QueueItem) -> bool {
    i.source == super::queue::ItemSource::Smart
}

/// Upcoming kinds with the playing song first: C a playlist song, S a suggestion.
fn rhythm(s: &PlayerState) -> String {
    let cur = s.queue.current.as_ref().map_or("", |c| if is_smart(c) { "S" } else { "C" });
    let rest: String = s.queue.next_up.iter().map(|i| if is_smart(i) { 'S' } else { 'C' }).collect();
    format!("{cur}{rest}")
}

const SONGS: [&str; 7] = ["a", "b", "c", "d", "e", "f", "g"];
const ALL: [&str; 11] = ["a", "b", "c", "d", "e", "f", "g", "x", "y", "z", "w"];

#[tokio::test]
async fn smart_shuffle_is_for_playlists_and_liked_songs_only() {
    let r = rig(&ALL, 30.0, true, PlayerConfig::default()).await;
    r.player.play_context(album("al", &SONGS), Some("a".into()), Some(true)).await.unwrap();
    assert!(r.player.set_smart_shuffle(true).await.is_err(), "not on an album");
    let s = r.player.state().await.unwrap();
    assert!(s.shuffle && !s.smart_shuffle);
    // A smart preference stored for an album id does nothing either.
    r.player.set_context_smart_shuffle("al".into(), true).await.unwrap_or(());
    r.player.play_context(album("al", &SONGS), Some("a".into()), Some(true)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(r.resolver.more_calls.lock().iter().all(|m| !m.smart));
    // Liked Songs has it.
    let liked = PlayContext { kind: ContextKind::Liked, id: Some("liked".into()), track_ids: Some(SONGS.iter().map(|s| s.to_string()).collect()) };
    *r.resolver.more_batches.lock() = vec![vec!["x".into(), "y".into(), "z".into()]];
    r.player.play_context(liked, Some("a".into()), Some(true)).await.unwrap();
    r.player.set_smart_shuffle(true).await.unwrap();
    let s = wait_state(&r.player, |s| s.queue.next_up.iter().any(is_smart)).await;
    assert!(s.smart_shuffle && s.smart_contexts.contains(&"liked".to_string()));
}

#[tokio::test]
async fn smart_shuffle_builds_one_fixed_list_two_songs_to_one_suggestion() {
    let r = rig(&ALL, 30.0, true, PlayerConfig::default()).await;
    *r.resolver.more_batches.lock() = vec![vec!["x".into(), "y".into(), "z".into()], vec!["w".into()]];
    r.player.set_context_smart_shuffle("pl".into(), true).await.unwrap();
    assert!(r.player.state().await.unwrap().shuffled_contexts.contains(&"pl".to_string()));
    r.player.play_context(playlist("pl", &SONGS), None, None).await.unwrap();
    let s = wait_state(&r.player, |s| s.queue.next_up.iter().any(is_smart)).await;
    assert!(s.shuffle && s.smart_shuffle);
    assert_eq!(rhythm(&s), "CCSCCSCCSC");
    let req = r.resolver.more_calls.lock()[0].clone();
    assert!(req.smart && req.kind == ContextKind::Playlist);
    assert_eq!(req.n, 3);
    assert!(SONGS.iter().all(|t| req.avoid.contains(&t.to_string())), "not already in the playlist");
    assert_eq!(req.avoid_artists.len(), 2, "the playlist's artists are left out");
    // Songs get used up: nothing new is asked for.
    r.player.next().await.unwrap();
    r.player.next().await.unwrap();
    r.player.next().await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(r.resolver.more_calls.lock().iter().filter(|m| m.smart).count(), 1);
    assert_eq!(r.player.state().await.unwrap().queue.next_up.iter().filter(|i| is_smart(i)).count(), 2);
}

#[tokio::test]
async fn removing_a_suggestion_skips_it_and_builds_new_ones() {
    let r = rig(&ALL, 30.0, true, PlayerConfig::default()).await;
    *r.resolver.more_batches.lock() = vec![vec!["x".into(), "y".into(), "z".into()], vec!["w".into(), "y".into()]];
    r.player.set_context_smart_shuffle("pl".into(), true).await.unwrap();
    r.player.play_context(playlist("pl", &SONGS), None, None).await.unwrap();
    wait_state(&r.player, |s| s.queue.next_up.iter().any(is_smart)).await;
    assert!(r.player.smart_remove().await.is_err(), "a playlist song is playing");
    r.player.next().await.unwrap();
    r.player.next().await.unwrap();
    let s = r.player.state().await.unwrap();
    assert_eq!(tid(&s.track), "x");
    r.player.smart_remove().await.unwrap();
    let s = wait_state(&r.player, |s| s.queue.next_up.iter().any(|i| i.track.id == "w")).await;
    assert!(!is_smart(s.queue.current.as_ref().unwrap()), "on to the next playlist song");
    assert_eq!(r.resolver.more_calls.lock().iter().filter(|m| m.smart).count(), 2);
    assert!(s.queue.next_up.iter().all(|i| i.track.id != "z"), "the old suggestions went");
    assert_eq!(rhythm(&s), "CCSCCSC");
}

#[tokio::test]
async fn a_kept_suggestion_loses_its_badge_and_keeps_playing() {
    let r = rig(&ALL, 30.0, true, PlayerConfig::default()).await;
    *r.resolver.more_batches.lock() = vec![vec!["x".into(), "y".into(), "z".into()]];
    r.player.set_context_smart_shuffle("pl".into(), true).await.unwrap();
    r.player.play_context(playlist("pl", &SONGS), None, None).await.unwrap();
    wait_state(&r.player, |s| s.queue.next_up.iter().any(is_smart)).await;
    r.player.next().await.unwrap();
    r.player.next().await.unwrap();
    let cur = r.player.state().await.unwrap().queue.current.unwrap();
    assert!(is_smart(&cur));
    r.player.smart_keep(cur.item_id.clone()).await.unwrap();
    let s = r.player.state().await.unwrap();
    let now = s.queue.current.unwrap();
    assert_eq!((now.item_id.clone(), is_smart(&now)), (cur.item_id.clone(), false));
    assert!(s.status != PlayerStatus::Idle);
    assert!(r.player.smart_keep(cur.item_id).await.is_err());
}

#[tokio::test]
async fn turning_smart_shuffle_off_mid_play_keeps_the_song_and_the_order() {
    let r = rig(&ALL, 30.0, true, PlayerConfig::default()).await;
    *r.resolver.more_batches.lock() = vec![vec!["x".into(), "y".into(), "z".into()]];
    r.player.set_context_smart_shuffle("pl".into(), true).await.unwrap();
    r.player.play_context(playlist("pl", &SONGS), None, None).await.unwrap();
    wait_state(&r.player, |s| s.queue.next_up.iter().any(is_smart)).await;
    r.player.next().await.unwrap();
    r.player.next().await.unwrap();
    let before = r.player.state().await.unwrap();
    let playing = before.queue.current.clone().unwrap();
    assert!(is_smart(&playing));
    let order: Vec<String> = before.queue.next_up.iter().filter(|i| !is_smart(i)).map(|i| i.track.id.clone()).collect();
    r.player.set_smart_shuffle(false).await.unwrap();
    let s = r.player.state().await.unwrap();
    assert!(!s.shuffle && !s.smart_shuffle && s.smart_contexts.is_empty());
    assert_eq!(s.queue.current.unwrap().item_id, playing.item_id, "the suggestion carries on, badge and all");
    let after: Vec<String> = s.queue.next_up.iter().map(|i| i.track.id.clone()).collect();
    assert_eq!(after, order, "no suggestions left, shuffled order kept");
}

#[tokio::test]
async fn the_setting_takes_smart_shuffle_out_everywhere() {
    let r = rig(&ALL, 30.0, true, PlayerConfig::default()).await;
    *r.resolver.more_batches.lock() = vec![vec!["x".into(), "y".into(), "z".into()], vec!["w".into()]];
    r.player.set_context_smart_shuffle("pl".into(), true).await.unwrap();
    r.player.play_context(playlist("pl", &SONGS), None, None).await.unwrap();
    wait_state(&r.player, |s| s.queue.next_up.iter().any(is_smart)).await;
    r.player.set_smart_allowed(false).await.unwrap();
    let s = r.player.state().await.unwrap();
    assert!(s.shuffle && !s.smart_shuffle, "plain shuffle stays");
    assert!(!s.queue.next_up.iter().any(is_smart));
    r.player.set_smart_allowed(true).await.unwrap();
    wait_state(&r.player, |s| s.smart_shuffle && s.queue.next_up.iter().any(is_smart)).await;
}

#[tokio::test]
async fn autoplay_takes_over_after_the_last_song_without_badges() {
    let r = rig(&ALL, 30.0, true, PlayerConfig::default()).await;
    *r.resolver.more_batches.lock() = vec![vec!["x".into()], vec!["w".into()]];
    r.player.set_context_smart_shuffle("pl".into(), true).await.unwrap();
    r.player.play_context(playlist("pl", &["a", "b", "c"]), Some("a".into()), None).await.unwrap();
    let s = wait_state(&r.player, |s| s.queue.next_up.iter().any(is_smart)).await;
    assert_eq!(rhythm(&s), "CCSC");
    r.player.next().await.unwrap();
    r.player.next().await.unwrap();
    r.player.next().await.unwrap();
    let s = wait_state(&r.player, |s| s.queue.next_up.iter().any(|i| i.track.id == "w")).await;
    let w = s.queue.next_up.iter().find(|i| i.track.id == "w").unwrap();
    assert_eq!(w.source, super::queue::ItemSource::Autoplay);
    let calls = r.resolver.more_calls.lock().clone();
    assert_eq!((calls.len(), calls[1].smart), (2, false));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn smart_shuffle_is_remembered_per_playlist_across_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("queue.json");
    let cfg = || PlayerConfig { persist_path: Some(path.clone()), ..Default::default() };
    {
        let r = rig(&ALL, 5.0, true, cfg()).await;
        r.player.set_context_smart_shuffle("one".into(), true).await.unwrap();
        r.player.set_context_shuffle("two".into(), true).await.unwrap();
        r.player.set_context_smart_shuffle("liked".into(), true).await.unwrap();
        r.player.set_context_smart_shuffle("liked".into(), false).await.unwrap();
        r.player.flush().await;
    }
    let r = rig(&ALL, 5.0, true, cfg()).await;
    let s = r.player.state().await.unwrap();
    assert_eq!(s.smart_contexts, vec!["one".to_string()]);
    assert!(s.shuffled_contexts.contains(&"one".to_string()) && s.shuffled_contexts.contains(&"two".to_string()));
    assert!(!s.shuffled_contexts.contains(&"liked".to_string()), "smart shuffle off is off");
    *r.resolver.more_batches.lock() = vec![vec!["x".into(), "y".into(), "z".into()]];
    r.player.play_context(playlist("one", &SONGS), None, None).await.unwrap();
    wait_state(&r.player, |s| s.smart_shuffle && s.queue.next_up.iter().any(is_smart)).await;
}

#[tokio::test]
async fn smooth_transitions_last_for_the_context_they_were_turned_on_for() {
    let r = rig(&["a", "b", "c"], 30.0, true, PlayerConfig::default()).await;
    r.player.play_context(album("al", &["a", "b"]), None, Some(false)).await.unwrap();
    r.player.set_smooth_transitions(true).await.unwrap();
    assert!(r.player.state().await.unwrap().smooth_transitions);
    r.player.play_context(ctx(&["c"]), None, Some(false)).await.unwrap();
    assert!(!r.player.state().await.unwrap().smooth_transitions, "another context: off again");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compare_files_come_in_one_at_a_time_and_play_from_the_cache() {
    let dir = tempfile::tempdir().unwrap();
    let cache_dir = dir.path().join("cache");
    let r = rig(&["a", "b"], 1.0, false, PlayerConfig { cache_dir: Some(cache_dir.clone()), ..Default::default() }).await;
    // One transfer at a time, and slowish, so overlapping would show.
    r.server.state.exclusive.store(true, std::sync::atomic::Ordering::SeqCst);
    for route in r.server.state.routes.lock().values_mut() {
        route.chunk_delay = Some(Duration::from_millis(5));
    }
    let tracks = r.player.lookup_tracks(&["a".into(), "b".into()]).await.unwrap();
    assert!(!tracks.iter().any(|t| r.player.on_device(t)));
    let seen = Mutex::new(Vec::<(usize, f32)>::new());
    let progress = |i: usize, f: f32| seen.lock().push((i, f));
    r.player.fetch_whole(&tracks, &progress, &|| true).await.unwrap();
    assert!(tracks.iter().all(|t| r.player.on_device(t)), "both whole files are here");
    assert_eq!(r.server.state.killed.load(std::sync::atomic::Ordering::SeqCst), 0, "never two transfers at once");
    let seen = seen.lock().clone();
    let last_a = seen.iter().rposition(|p| p.0 == 0).unwrap();
    let first_b = seen.iter().position(|p| p.0 == 1).unwrap();
    assert!(last_a < first_b, "a finished before b started: {seen:?}");
    assert_eq!(seen.last(), Some(&(1, 1.0)));

    // Switching is a local open: the server isn't asked again.
    let asked = r.server.state.requests.load(std::sync::atomic::Ordering::SeqCst);
    r.player.play_context_at(ctx(&["b"]), Some("b".into()), 500, false).await.unwrap();
    r.player.play_context_at(ctx(&["a"]), Some("a".into()), 500, false).await.unwrap();
    let st = r.player.state().await.unwrap();
    assert_eq!(st.track.unwrap().id, "a");
    assert_eq!(r.server.state.requests.load(std::sync::atomic::Ordering::SeqCst), asked);
    r.player.release_whole();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compare_fetch_fails_cleanly_when_a_file_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let r = rig(&["a"], 1.0, false, PlayerConfig { cache_dir: Some(dir.path().join("cache")), ..Default::default() }).await;
    let mut gone = track("gone", "A", "/p/gone");
    gone.duration_ms = 1_000;
    r.resolver.tracks.lock().insert("gone".into(), gone.clone());
    let a = r.player.lookup_tracks(&["a".into()]).await.unwrap().remove(0);
    let err = r.player.fetch_whole(&[a.clone(), gone.clone()], &|_, _| {}, &|| true).await.unwrap_err();
    assert_eq!(err.kind(), "network");
    assert!(r.player.on_device(&a) && !r.player.on_device(&gone));
    // Stopped (Compare closed) before it starts: nothing is fetched.
    let dir2 = tempfile::tempdir().unwrap();
    let r2 = rig(&["b"], 1.0, false, PlayerConfig { cache_dir: Some(dir2.path().join("cache")), ..Default::default() }).await;
    let b = r2.player.lookup_tracks(&["b".into()]).await.unwrap().remove(0);
    assert!(r2.player.fetch_whole(std::slice::from_ref(&b), &|_, _| {}, &|| false).await.is_err());
    assert!(!r2.player.on_device(&b));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compare_needs_the_cache() {
    let r = rig(&["a"], 1.0, false, PlayerConfig::default()).await;
    let a = r.player.lookup_tracks(&["a".into()]).await.unwrap().remove(0);
    let err = r.player.fetch_whole(&[a], &|_, _| {}, &|| true).await.unwrap_err();
    assert_eq!(err.kind(), "invalid");
}

/// Every tracking event that arrives within `ms`.
async fn drain_tracking(rx: &mut broadcast::Receiver<TrackingEvent>, ms: u64) -> Vec<TrackingEvent> {
    let mut out = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
    while let Ok(Ok(e)) = tokio::time::timeout_at(deadline, rx.recv()).await {
        out.push(e);
    }
    out
}

fn mentions(e: &TrackingEvent, id: &str) -> bool {
    match e {
        TrackingEvent::TrackStarted { track, .. } | TrackingEvent::TrackEnded { track, .. } => track.id == id,
        TrackingEvent::Progress { track_id, .. }
        | TrackingEvent::Paused { track_id, .. }
        | TrackingEvent::Resumed { track_id, .. }
        | TrackingEvent::Seeked { track_id, .. } => track_id == id,
        #[allow(unreachable_patterns)]
        _ => false,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compare_puts_the_listening_back_exactly_and_reports_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("queue.json");
    let mut r = rig(
        &["a", "b", "c", "x"],
        3.0,
        true,
        PlayerConfig { persist_path: Some(path.clone()), persist_debounce: Duration::from_millis(10), ..Default::default() },
    )
    .await;
    r.player.play_context(ctx(&["a", "b", "c"]), Some("b".into()), Some(false)).await.unwrap();
    r.player.set_repeat(Repeat::All).await.unwrap();
    r.player.queue_add(vec!["c".into()], AddAt::Next).await.unwrap();
    next_tracking(&mut r.tracking, started("b")).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let before = r.player.state().await.unwrap();
    assert_eq!(before.status, PlayerStatus::Playing);
    drain_tracking(&mut r.tracking, 20).await;

    // Compare starts: the playing song is reported paused, then silence.
    r.player.hold().await.unwrap();
    let e = next_tracking(&mut r.tracking, |e| !matches!(e, TrackingEvent::Progress { .. })).await;
    assert!(matches!(&e, TrackingEvent::Paused { track_id, .. } if track_id == "b"), "{e:?}");
    r.player.play_context_at(ctx(&["x"]), Some("x".into()), 500, true).await.unwrap();
    wait_state(&r.player, |s| tid(&s.track) == "x" && s.status == PlayerStatus::Playing).await;
    r.player.set_ab_loop(Some(AbLoop { a_ms: 500, b_ms: 2_000 })).await.unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;
    r.player.play_context_at(ctx(&["x"]), Some("x".into()), 1_000, true).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    r.player.flush().await;
    let during = drain_tracking(&mut r.tracking, 50).await;
    assert!(during.is_empty(), "nothing is reported while comparing: {during:?}");
    // The saved queue (resume point, queue file) is still the user's.
    let saved = super::persist::load(&path).unwrap();
    assert_eq!(saved.queue.current().unwrap().track.id, "b");

    // Compare closes: the same queue, context, position, repeat, playing.
    r.player.unhold().await.unwrap();
    let after = wait_state(&r.player, |s| s.status == PlayerStatus::Playing).await;
    assert_eq!(tid(&after.track), "b");
    assert_eq!(after.queue, before.queue);
    assert_eq!(after.repeat, Repeat::All);
    assert_eq!(after.shuffle, before.shuffle);
    assert_eq!(after.ab_loop, None);
    assert!(after.position_ms + 50 >= before.position_ms, "{} vs {}", after.position_ms, before.position_ms);
    // It carries on as the same play: a resume, never a new start, and
    // the compared song is never mentioned.
    let back = drain_tracking(&mut r.tracking, 500).await;
    assert!(back.iter().any(|e| matches!(e, TrackingEvent::Resumed { track_id, .. } if track_id == "b")), "{back:?}");
    assert!(!back.iter().any(|e| matches!(e, TrackingEvent::TrackStarted { .. })), "{back:?}");
    assert!(!back.iter().any(|e| mentions(e, "x")), "{back:?}");
    r.player.flush().await;
    assert_eq!(super::persist::load(&path).unwrap().queue.current().unwrap().track.id, "b");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compare_from_a_paused_song_comes_back_paused() {
    let mut r = rig(&["a", "x"], 3.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a"]), None, Some(false)).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.player.pause().await.unwrap();
    let before = wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    drain_tracking(&mut r.tracking, 50).await;
    r.player.hold().await.unwrap();
    r.player.hold().await.unwrap(); // twice keeps the first
    r.player.play_context_at(ctx(&["x"]), Some("x".into()), 0, true).await.unwrap();
    wait_state(&r.player, |s| tid(&s.track) == "x" && s.status == PlayerStatus::Playing).await;
    r.player.unhold().await.unwrap();
    let after = r.player.state().await.unwrap();
    assert_eq!((tid(&after.track), after.status, after.position_ms), ("a".into(), PlayerStatus::Paused, before.position_ms));
    assert_eq!(after.queue, before.queue);
    assert!(drain_tracking(&mut r.tracking, 100).await.is_empty(), "a paused song stays quiet");
    // Play carries on the same play.
    r.player.resume().await.unwrap();
    let ev = drain_tracking(&mut r.tracking, 500).await;
    assert!(ev.iter().any(|e| matches!(e, TrackingEvent::Resumed { track_id, .. } if track_id == "a")), "{ev:?}");
    assert!(!ev.iter().any(|e| matches!(e, TrackingEvent::TrackStarted { .. })), "{ev:?}");
    // Nothing held: unhold does nothing.
    r.player.unhold().await.unwrap();
    assert_eq!(tid(&r.player.state().await.unwrap().track), "a");
}

async fn wait_errors(r: &Rig, n: usize) -> Vec<ErrorPayload> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let errs = r.sink.errors.lock().clone();
        if errs.len() >= n {
            return errs;
        }
        assert!(Instant::now() < deadline, "only {} errors", errs.len());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_out_of_reach_is_waited_for_and_the_music_plays_on_by_itself() {
    // The server goes away after the first song: the next one isn't
    // skipped (nor the rest after it), playback waits on it with a notice.
    let mut r = rig(&["a", "b", "c"], 0.3, false, PlayerConfig::default()).await;
    r.resolver.unreachable.lock().extend(["b".to_string(), "c".to_string()]);
    r.player.play_context(ctx(&["a", "b", "c"]), None, Some(false)).await.unwrap();
    let s = wait_state(&r.player, |s| s.waiting && tid(&s.track) == "b").await;
    assert_eq!((s.status, s.position_ms), (PlayerStatus::Buffering, 0));
    assert_eq!(next_ids(&s), vec!["c"]);
    let errs = wait_errors(&r, 1).await;
    assert_eq!((errs[0].kind.as_str(), errs[0].message.as_str()), ("waiting", WAITING_MESSAGE));
    assert_eq!(errs[0].track_id.as_deref(), Some("b"));
    // Two more tries, still nothing: it goes on waiting, and says no more.
    tokio::time::sleep(Duration::from_millis(3_300)).await;
    assert!(r.player.state().await.unwrap().waiting);
    // Back: no Play needed.
    r.resolver.unreachable.lock().clear();
    next_tracking(&mut r.tracking, ended("c")).await;
    let want = concat(&r, &["a", "b", "c"]);
    assert_eq!(settled_samples(&r.cap, want.len()).await, want);
    assert_eq!(r.sink.errors.lock().len(), 1);
    assert_eq!(r.player.problems().len(), 1, "the tries aren't listed one by one");
    assert!(!r.player.state().await.unwrap().waiting);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn songs_that_keep_stopping_to_load_ask_for_smaller_streams() {
    let told = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = told.clone();
    let config = PlayerConfig {
        weak_signal: super::player::WeakSignal(Arc::new(move || {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })),
        ..Default::default()
    };
    let mut r = rig(&["a"], 20.0, true, config).await;
    // Slower than it plays: under a tenth of a second of music at a time.
    for route in r.server.state.routes.lock().values_mut() {
        route.chunk_delay = Some(Duration::from_millis(200));
    }
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    let deadline = Instant::now() + Duration::from_secs(12);
    while told.load(std::sync::atomic::Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline, "never told");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_ends_the_wait_and_play_tries_again_at_once() {
    let mut r = rig(&["a", "b"], 0.3, false, PlayerConfig::default()).await;
    r.resolver.unreachable.lock().extend(["a".to_string(), "b".to_string()]);
    r.player.play_context(ctx(&["a", "b"]), None, Some(false)).await.unwrap();
    wait_state(&r.player, |s| s.waiting && s.status == PlayerStatus::Buffering).await;
    r.player.pause().await.unwrap();
    let s = r.player.state().await.unwrap();
    assert_eq!((s.status, s.waiting), (PlayerStatus::Paused, false));
    // Back while paused: it was paused by hand, so it stays that way.
    r.resolver.unreachable.lock().clear();
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    assert_eq!(r.player.state().await.unwrap().status, PlayerStatus::Paused);
    r.player.resume().await.unwrap();
    next_tracking(&mut r.tracking, ended("b")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_that_stays_away_is_not_waited_for_forever() {
    let config = PlayerConfig { wait_limit: Duration::from_millis(500), ..Default::default() };
    let mut r = rig(&["a", "b", "c"], 0.3, false, config).await;
    r.resolver.unreachable.lock().extend(["b".to_string(), "c".to_string()]);
    r.player.play_context(ctx(&["a", "b", "c"]), None, Some(false)).await.unwrap();
    wait_state(&r.player, |s| s.waiting).await;
    let s = wait_state(&r.player, |s| s.status == PlayerStatus::Paused && tid(&s.track) == "b").await;
    assert!(!s.waiting);
    assert_eq!(next_ids(&s), vec!["c"]);
    let errs = wait_errors(&r, 2).await;
    assert_eq!(errs.iter().map(|e| e.message.as_str()).collect::<Vec<_>>(), [WAITING_MESSAGE, UNREACHABLE_MESSAGE]);
    // Back later: Play picks up the same song and carries on.
    r.resolver.unreachable.lock().clear();
    r.player.resume().await.unwrap();
    next_tracking(&mut r.tracking, ended("c")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn offline_by_choice_pauses_instead_of_waiting() {
    let r = rig(&["a"], 0.3, false, PlayerConfig::default()).await;
    r.resolver.unreachable.lock().insert("a".into());
    r.resolver.chose_offline.store(true, std::sync::atomic::Ordering::SeqCst);
    r.player.play_context(ctx(&["a"]), None, Some(false)).await.unwrap();
    let s = wait_state(&r.player, |s| s.status == PlayerStatus::Paused).await;
    assert!(!s.waiting);
    assert_eq!(wait_errors(&r, 1).await[0].message, UNREACHABLE_MESSAGE);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_during_the_wait_plays_on_afterwards() {
    let mut r = rig(&["a"], 0.3, false, PlayerConfig::default()).await;
    r.resolver.unreachable.lock().insert("a".into());
    r.player.play_context(ctx(&["a"]), None, Some(false)).await.unwrap();
    wait_state(&r.player, |s| s.waiting).await;
    r.player.interruption(true, false);
    wait_state(&r.player, |s| s.status == PlayerStatus::Paused && !s.waiting).await;
    r.resolver.unreachable.lock().clear();
    r.player.interruption(false, true);
    next_tracking(&mut r.tracking, ended("a")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unreachable_server_while_offline_moves_on_to_songs_on_this_computer() {
    let mut r = rig(&["a", "b", "c"], 0.3, false, PlayerConfig::default()).await;
    // The app thinks a and c are here, but a turns out not to be.
    r.resolver.unreachable.lock().insert("a".into());
    *r.resolver.playable.lock() = Some(["a".to_string(), "c".to_string()].into_iter().collect());
    r.player
        .play_context(ctx(&["a", "b", "c"]), None, Some(false))
        .await
        .unwrap();
    next_tracking(&mut r.tracking, ended("c")).await;
    let errs = r.sink.errors.lock().clone();
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert_eq!((errs[0].kind.as_str(), errs[0].message.as_str()), ("network", OFFLINE_SKIP_MESSAGE));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pausing_keeps_it_paused_even_when_another_song_could_play() {
    let r = rig(&["a", "b", "c"], 0.3, false, PlayerConfig::default()).await;
    r.resolver.unreachable.lock().insert("a".into());
    *r.resolver.playable.lock() = Some(["a".to_string(), "c".to_string()].into_iter().collect());
    *r.resolver.slow_playable.lock() = Duration::from_millis(400);
    r.player.play_context(ctx(&["a", "b", "c"]), None, Some(false)).await.unwrap();
    wait_state(&r.player, |s| s.waiting).await;
    // Paused before it's known that c is here.
    r.player.pause().await.unwrap();
    tokio::time::sleep(Duration::from_millis(900)).await;
    let s = r.player.state().await.unwrap();
    assert_eq!((s.status, tid(&s.track)), (PlayerStatus::Paused, "a".into()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jumping_around_in_a_song_isnt_a_weak_signal() {
    let told = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = told.clone();
    let config = PlayerConfig {
        weak_signal: super::player::WeakSignal(Arc::new(move || {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })),
        ..Default::default()
    };
    let mut r = rig(&["a"], 60.0, true, config).await;
    for route in r.server.state.routes.lock().values_mut() {
        route.chunk_delay = Some(Duration::from_millis(10));
    }
    r.player.play_context(ctx(&["a"]), None, None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    for to in [40_000, 20_000, 50_000, 5_000] {
        r.player.seek(to).await.unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    wait_state(&r.player, |s| s.status == PlayerStatus::Playing).await;
    assert_eq!(told.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_song_cut_short_by_a_lost_connection_plays_on_from_there() {
    let mut r = rig(&["a", "b"], 8.0, false, PlayerConfig::default()).await;
    let body = r.bodies[1].1.clone();
    // About 1.7 s of b arrives, then the server answers nothing but errors.
    r.server.add(
        "/t/b",
        Route {
            body: body.clone(),
            drop_after: Some(300_000),
            drops: 1,
            then_status: Some(503),
            ..Default::default()
        },
    );
    r.player.play_context(ctx(&["a", "b"]), None, Some(false)).await.unwrap();
    next_tracking(&mut r.tracking, started("b")).await;
    let paused = next_tracking(&mut r.tracking, |e| {
        matches!(e, TrackingEvent::Paused { .. } | TrackingEvent::TrackEnded { .. })
    })
    .await;
    let TrackingEvent::Paused { track_id, position_ms } = paused else {
        panic!("a song cut short isn't a finished play: {paused:?}");
    };
    assert_eq!(track_id, "b");
    assert!((1_500..=1_750).contains(&position_ms), "{position_ms}");
    let s = wait_state(&r.player, |s| s.waiting).await;
    assert_eq!((tid(&s.track), s.position_ms), ("b".into(), position_ms));
    let errs = wait_errors(&r, 1).await;
    assert_eq!(errs[0].message, WAITING_MESSAGE);
    // A few tries later it's back: the same play carries on from there to
    // the end by itself.
    tokio::time::sleep(Duration::from_millis(3_500)).await;
    r.server.add("/t/b", Route { body, ..Default::default() });
    let ev = next_tracking(&mut r.tracking, |e| {
        matches!(e, TrackingEvent::Resumed { .. } | TrackingEvent::TrackStarted { .. } | TrackingEvent::Paused { .. })
    })
    .await;
    assert!(matches!(&ev, TrackingEvent::Resumed { track_id, .. } if track_id == "b"), "{ev:?}");
    let end = next_tracking(&mut r.tracking, ended("b")).await;
    let TrackingEvent::TrackEnded { completed, listened_ms, .. } = end else { unreachable!() };
    assert!(completed);
    assert!((7_950..=8_050).contains(&listened_ms), "{listened_ms}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_play_request_never_replaces_a_newer_one() {
    let r = rig(&["a", "b", "c"], 0.3, false, PlayerConfig::default()).await;
    *r.resolver.slow_context.lock() = Some(("a".into(), Duration::from_millis(300)));
    let slow = {
        let p = r.player.clone();
        tokio::spawn(async move { p.play_context(ctx(&["a", "b"]), None, Some(false)).await })
    };
    tokio::time::sleep(Duration::from_millis(30)).await;
    r.player.play_context(ctx(&["c"]), None, Some(false)).await.unwrap();
    slow.await.unwrap().unwrap();
    let s = r.player.state().await.unwrap();
    assert_eq!(tid(&s.track), "c", "the album clicked last keeps playing");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_song_listed_twice_starts_at_the_clicked_copy() {
    let r = rig(&["a", "b", "c"], 2.0, true, PlayerConfig::default()).await;
    r.player
        .play_context_from(ctx(&["a", "b", "a", "c"]), Some("a".into()), Some(2), Some(false))
        .await
        .unwrap();
    let s = r.player.state().await.unwrap();
    assert_eq!(tid(&s.track), "a");
    let nu: Vec<String> = s.queue.next_up.iter().map(|i| i.track.id.clone()).collect();
    assert_eq!(nu, vec!["c".to_string()]);
    // An index that no longer holds the song falls back to its first copy.
    r.player
        .play_context_from(ctx(&["a", "b", "a", "c"]), Some("a".into()), Some(1), Some(false))
        .await
        .unwrap();
    let s = r.player.state().await.unwrap();
    assert_eq!(tid(&s.track), "a");
    assert_eq!(s.queue.next_up.len(), 3);
}

#[test]
fn start_copy_counts_earlier_copies_of_the_song() {
    use super::player::start_copy_of;
    let t = |id: &str| track(id, "A", "/p");
    let list = vec![t("x"), t("y"), t("x"), t("x")];
    assert_eq!(start_copy_of(&list, Some("x".into()), Some(3)), (Some("x".into()), 2));
    assert_eq!(start_copy_of(&list, None, Some(1)), (Some("y".into()), 0));
    assert_eq!(start_copy_of(&list, Some("x".into()), Some(1)), (Some("x".into()), 0));
    assert_eq!(start_copy_of(&list, Some("x".into()), Some(9)), (Some("x".into()), 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jumping_to_the_row_that_just_became_current_keeps_it_playing() {
    let mut r = rig(&["a", "b", "c"], 3.0, true, PlayerConfig::default()).await;
    r.player.play_context(ctx(&["a", "b"]), None, Some(false)).await.unwrap();
    r.player.queue_add(vec!["c".into()], AddAt::Next).await.unwrap();
    r.player.next().await.unwrap();
    let s = wait_state(&r.player, |s| tid(&s.track) == "c" && s.status == super::events::PlayerStatus::Playing).await;
    let cur = s.queue.current.unwrap().item_id;
    // A user-queue song is in neither list once it plays; this used to be
    // "not found" and marked the song as ended.
    r.player.queue_jump(cur).await.unwrap();
    let s = r.player.state().await.unwrap();
    assert_eq!(tid(&s.track), "c");
    assert_eq!(s.status, super::events::PlayerStatus::Playing);
    // Its real end is still counted.
    r.player.seek(2_900).await.unwrap();
    let end = next_tracking(&mut r.tracking, ended("c")).await;
    let TrackingEvent::TrackEnded { completed, .. } = end else { unreachable!() };
    assert!(completed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_song_picks_up_where_it_was_left_until_started_over() {
    let mut r = rig(&["set", "b"], 40.0, true, PlayerConfig::default()).await;
    // A 30-minute set (the test audio is shorter; its length is what counts).
    r.resolver.tracks.lock().get_mut("set").unwrap().duration_ms = 30 * 60 * 1000;
    let play = |id: &'static str, ctx: &'static str| {
        let p = r.player.clone();
        async move { p.play_context(album(ctx, &["set", "b"]), Some(id.into()), None).await.unwrap() }
    };
    play("set", "one").await;
    next_tracking(&mut r.tracking, started("set")).await;
    r.player.pause().await.unwrap();
    r.player.seek(35_000).await.unwrap();
    play("b", "two").await;
    next_tracking(&mut r.tracking, started("b")).await;

    play("set", "three").await;
    let s = wait_state(&r.player, |s| tid(&s.track) == "set").await;
    assert!(s.position_ms >= 35_000, "{}", s.position_ms);
    assert_eq!(s.resumed_at_ms, Some(35_000));

    // A start that names its own place (another device at 0:00) starts there.
    play("b", "six").await;
    next_tracking(&mut r.tracking, started("b")).await;
    r.player.play_context_at(album("seven", &["set", "b"]), Some("set".into()), 0, false).await.unwrap();
    let s = wait_state(&r.player, |s| tid(&s.track) == "set").await;
    assert!(s.position_ms < 30_000, "{}", s.position_ms);
    assert_eq!(s.resumed_at_ms, None);
    // The place is still kept for a start from the top here.
    play("b", "eight").await;
    next_tracking(&mut r.tracking, started("b")).await;
    play("set", "nine").await;
    let s = wait_state(&r.player, |s| tid(&s.track) == "set").await;
    assert!(s.resumed_at_ms.is_some_and(|at| at >= 35_000), "{:?}", s.resumed_at_ms);

    // Start over: from the top, and the place is gone.
    r.player.seek(0).await.unwrap();
    let s = r.player.state().await.unwrap();
    assert_eq!(s.resumed_at_ms, None);
    play("b", "four").await;
    next_tracking(&mut r.tracking, started("b")).await;
    play("set", "five").await;
    let s = wait_state(&r.player, |s| tid(&s.track) == "set").await;
    assert!(s.position_ms < 30_000, "{}", s.position_ms);
    assert_eq!(s.resumed_at_ms, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_short_song_always_starts_from_the_top() {
    let mut r = rig(&["a", "b"], 40.0, true, PlayerConfig::default()).await;
    r.player.play_context(album("one", &["a", "b"]), Some("a".into()), None).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    r.player.pause().await.unwrap();
    r.player.seek(35_000).await.unwrap();
    r.player.play_context(album("two", &["a", "b"]), Some("b".into()), None).await.unwrap();
    next_tracking(&mut r.tracking, started("b")).await;
    r.player.play_context(album("three", &["a", "b"]), Some("a".into()), None).await.unwrap();
    let s = wait_state(&r.player, |s| tid(&s.track) == "a").await;
    assert!(s.position_ms < 30_000, "{}", s.position_ms);
    assert_eq!(s.resumed_at_ms, None);
}

/// Speed gate: a tapped song is heard quickly when the server answers at once.
/// Real devices keep their own times (Settings > Speed on this device); this
/// catches the start path itself getting slower.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tapped_song_is_heard_within_the_first_sound_budget() {
    let mut r = rig(&["a"], 2.0, true, PlayerConfig::default()).await;
    let tapped = Instant::now();
    r.player.play_context(ctx(&["a"]), None, Some(false)).await.unwrap();
    next_tracking(&mut r.tracking, started("a")).await;
    let took = tapped.elapsed();
    assert!(took < Duration::from_millis(2_000), "first sound took {took:?}");
    // The player kept the time for Settings.
    assert!(crate::speed::count(crate::speed::SpeedKind::FirstSound) > 0);
}
