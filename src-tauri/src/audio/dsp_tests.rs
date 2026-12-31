//! Crossfade, leveling, EQ and limiter through the whole engine, on a
//! capture output. All audio is generated at test time.

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::sync::mpsc::UnboundedReceiver;

use super::dsp::{self, Crossfade, DspSettings, Leveling, TrackAudio};
use super::engine::{Engine, EngineConfig, EngineDeps, EngineEvent};
use super::gate::TransferGate;
use super::http::{HttpConfig, http_client};
use super::output::{CaptureHandle, CaptureOutput, OutputFormat};
use super::source::{StreamSource, TrackResolver};
use super::testutil::*;
use crate::error::AppResult;
use crate::model::Track;

/// How far Normal moves the server's gains (which aim at its -21 LUFS).
const TO_NORMAL: f32 = dsp::LoudLevel::Normal.target_lufs() - dsp::DEFAULT_TARGET_LUFS;

const RATE: u32 = 44_100;

/// The fake resolver plus loudness data and a record of saved silence.
struct InfoResolver {
    inner: Arc<FakeResolver>,
    info: Mutex<HashMap<String, TrackAudio>>,
    saved: Mutex<Vec<(String, u64, u64)>>,
    measured: Mutex<Vec<(String, f32, f32)>>,
}

#[async_trait]
impl TrackResolver for InfoResolver {
    async fn stream(&self, track: &Track) -> AppResult<StreamSource> {
        self.inner.stream(track).await
    }
    async fn transcode(&self, track: &Track) -> AppResult<StreamSource> {
        self.inner.transcode(track).await
    }
    async fn audio_info(&self, track: &Track) -> Option<TrackAudio> {
        self.info.lock().get(&track.id).copied()
    }
    fn save_silence(&self, track_id: &str, head_ms: u64, tail_ms: u64) {
        self.saved.lock().push((track_id.into(), head_ms, tail_ms));
    }
    fn save_loudness(&self, track_id: &str, lufs: f32, peak: f32) {
        self.measured.lock().push((track_id.into(), lufs, peak));
    }
}

struct Rig {
    server: TestServer,
    res: Arc<InfoResolver>,
    engine: Engine,
    events: UnboundedReceiver<EngineEvent>,
    cap: CaptureHandle,
}

async fn rig(paced: bool) -> Rig {
    rig_ahead(paced, 2_000).await
}

/// A rig whose decoder runs `ahead_ms` ahead of playback.
async fn rig_ahead(paced: bool, ahead_ms: u64) -> Rig {
    let server = TestServer::start().await;
    let res = Arc::new(InfoResolver {
        inner: FakeResolver::new(&server),
        info: Mutex::new(HashMap::new()),
        saved: Mutex::new(Vec::new()),
        measured: Mutex::new(Vec::new()),
    });
    let (out, cap) = CaptureOutput::new(OutputFormat {
        sample_rate: RATE,
        channels: 2,
    });
    let out = if paced { out.realtime() } else { out };
    let (engine, events) = Engine::new(EngineDeps {
        resolver: res.clone(),
        cache: None,
        local: None,
        client: http_client(),
        rt: tokio::runtime::Handle::current(),
        output: Box::new(out),
        config: EngineConfig {
            buffer_ahead_ms: ahead_ms,
            ramp_ms: 0,
            declick_ms: 0,
            http: HttpConfig::default(),
            ..Default::default()
        },
        gate: TransferGate::new(),
    });
    Rig {
        server,
        res,
        engine,
        events,
        cap,
    }
}

fn tr(id: &str, album: &str, number: u32, secs: f64) -> Track {
    let mut t = track(id, "Artist", &format!("/library/parts/{id}/file.wav"));
    t.album_id = album.into();
    t.track_number = number;
    t.duration_ms = (secs * 1000.0) as u64;
    t
}

/// A stereo 16-bit WAV from a per-frame function.
fn wav(frames: usize, f: impl Fn(usize) -> (f32, f32)) -> Vec<u8> {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut cur = Cursor::new(Vec::new());
    {
        let mut w = hound::WavWriter::new(&mut cur, spec).unwrap();
        for i in 0..frames {
            let (l, r) = f(i);
            w.write_sample((l * i16::MAX as f32) as i16).unwrap();
            w.write_sample((r * i16::MAX as f32) as i16).unwrap();
        }
        w.finalize().unwrap();
    }
    cur.into_inner()
}

fn secs(s: f64) -> usize {
    (s * RATE as f64) as usize
}

fn tone(i: usize, amp: f32) -> f32 {
    (2.0 * std::f32::consts::PI * 440.0 * i as f32 / RATE as f32).sin() * amp
}

async fn until(rx: &mut UnboundedReceiver<EngineEvent>, stop: impl Fn(&EngineEvent) -> bool) -> Vec<EngineEvent> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut out = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Some(e)) => {
                let done = stop(&e);
                out.push(e);
                if done {
                    return out;
                }
            }
            _ => panic!("timed out; got {out:?}"),
        }
    }
}

fn drained(e: &EngineEvent) -> bool {
    matches!(e, EngineEvent::Drained { .. })
}

/// Waits until `n` segments are loaded and all are decoded to the end. A
/// crossfade is only decided once the next track is decoded far enough
/// (otherwise the change is gapless by design), so tests that check the
/// fade wait for decoding, not for a fixed time.
async fn wait_decoded(engine: &Engine, n: usize) {
    // Hang guard only: the loop returns as soon as decoding is done.
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let (segs, done) = engine.decoded();
        if segs >= n && done {
            return;
        }
        assert!(Instant::now() < deadline, "never decoded ({segs} segments, done {done})");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Loads `a` paused with `b` next, lets both decode, then plays to the end.
async fn play_pair(r: &mut Rig, a: Track, b: Track, s: DspSettings) -> (Vec<EngineEvent>, u64, u64) {
    r.engine.set_dsp(s);
    let key = r.engine.load(a, "ia".into(), 0, false).unwrap();
    let nk = r.engine.set_next(Some((b, "ib".into())), key).unwrap();
    wait_decoded(&r.engine, 2).await;
    r.engine.play().unwrap();
    (until(&mut r.events, drained).await, key, nk)
}

fn add(r: &Rig, id: &str, body: Vec<u8>) {
    r.server.add(&format!("/t/{id}"), Route { body, ..Default::default() });
}

fn fixed(ms: u64) -> DspSettings {
    DspSettings {
        crossfade: Crossfade::Fixed { ms },
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fixed_crossfade_keeps_constant_power() {
    let mut r = rig(false).await;
    // A on the left only, B on the right only: during the fade the
    // left/right levels are the two curves.
    add(&r, "a", wav(secs(2.0), |_| (0.5, 0.0)));
    add(&r, "b", wav(secs(2.0), |_| (0.0, 0.5)));
    let (ev, key, nk) = play_pair(&mut r, tr("a", "x", 1, 2.0), tr("b", "y", 1, 2.0), fixed(1_000)).await;
    let total = secs(3.0);
    let got = settled_samples(&r.cap, total * 2).await;
    assert_eq!(got.len() / 2, total, "a 1 s overlap");
    let lvl = 0.5f32 * 16383.0 / 16384.0;
    for i in secs(1.0)..secs(2.0) {
        let (l, rr) = (got[i * 2], got[i * 2 + 1]);
        let p = l * l + rr * rr;
        assert!((p - lvl * lvl).abs() < 1e-3, "frame {i}: power {p}");
    }
    // Before and after the overlap, each track alone at full level.
    assert!((got[secs(0.5) * 2] - lvl).abs() < 1e-4 && got[secs(0.5) * 2 + 1] == 0.0);
    assert!(got[secs(2.5) * 2] == 0.0 && (got[secs(2.5) * 2 + 1] - lvl).abs() < 1e-4);
    // The outgoing track ends (with its full listened time) as the next
    // starts.
    let order: Vec<String> = ev
        .iter()
        .filter_map(|e| match e {
            EngineEvent::Started { key, .. } => Some(format!("start{key}")),
            EngineEvent::Ended { key, listened_ms, .. } => Some(format!("end{key}:{listened_ms}")),
            _ => None,
        })
        .collect();
    assert_eq!(
        order,
        vec![format!("start{key}"), format!("end{key}:2000"), format!("start{nk}"), format!("end{nk}:2000")]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn smart_crossfade_overlaps_the_measured_silence() {
    let mut r = rig(false).await;
    // A: 3 s of tone then 2 s of silence. B: 1.5 s of silence then 3 s.
    add(&r, "a", wav(secs(5.0), |i| if i < secs(3.0) { (tone(i, 0.5), 0.0) } else { (0.0, 0.0) }));
    add(&r, "b", wav(secs(4.5), |i| if i >= secs(1.5) { (0.0, tone(i, 0.5)) } else { (0.0, 0.0) }));
    let s = DspSettings {
        crossfade: Crossfade::Smart,
        ..Default::default()
    };
    play_pair(&mut r, tr("a", "x", 1, 5.0), tr("b", "y", 1, 4.5), s).await;
    let got = settled_samples(&r.cap, secs(6.0) * 2).await;
    // 3.5 s of silence cut: A's tone runs straight into B's.
    let frames = got.len() / 2;
    let win = secs(0.05);
    assert!(frames.abs_diff(secs(6.0)) <= win, "{frames} frames");
    // A's tone is untouched; B's tone follows right after.
    let a_ref: Vec<f32> = (0..secs(3.0)).map(|i| tone(i, 0.5)).collect();
    for i in (0..secs(3.0)).step_by(97) {
        assert!((got[i * 2] - a_ref[i]).abs() < 1e-3, "A at {i}");
    }
    let b_start = (0..frames).find(|&i| got[i * 2 + 1].abs() > 1e-3).unwrap();
    assert!(b_start.abs_diff(secs(3.0)) <= win, "B starts at {b_start}");
    // Both tracks' silence was measured and handed over for saving.
    let saved = r.res.saved.lock().clone();
    let a = saved.iter().find(|s| s.0 == "a").expect("A saved");
    let b = saved.iter().find(|s| s.0 == "b").expect("B saved");
    assert_eq!((a.1, a.2), (0, 2000));
    assert_eq!((b.1, b.2), (1500, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn smart_crossfade_is_capped_at_eight_seconds() {
    let mut r = rig(false).await;
    // 6 s of quiet tail plus 5 s of quiet head: only 8 s overlap.
    add(&r, "a", wav(secs(9.0), |i| if i < secs(3.0) { (tone(i, 0.5), 0.0) } else { (0.0, 0.0) }));
    add(&r, "b", wav(secs(9.0), |i| if i >= secs(5.0) { (0.0, tone(i, 0.5)) } else { (0.0, 0.0) }));
    let s = DspSettings {
        crossfade: Crossfade::Smart,
        ..Default::default()
    };
    play_pair(&mut r, tr("a", "x", 1, 9.0), tr("b", "y", 1, 9.0), s).await;
    let got = settled_samples(&r.cap, secs(10.0) * 2).await;
    assert_eq!(got.len() / 2, secs(10.0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cold_endings_are_not_faded() {
    let mut r = rig(false).await;
    // A ends at full level; B has a 1 s quiet lead-in.
    let a = wav(secs(2.0), |i| (tone(i, 0.5), tone(i, 0.4)));
    add(&r, "a", a.clone());
    add(&r, "b", wav(secs(3.0), |i| if i >= secs(1.0) { (tone(i, 0.5), 0.0) } else { (0.0, 0.0) }));
    let s = DspSettings {
        crossfade: Crossfade::Smart,
        ..Default::default()
    };
    play_pair(&mut r, tr("a", "x", 1, 2.0), tr("b", "y", 1, 3.0), s).await;
    let got = settled_samples(&r.cap, secs(4.0) * 2).await;
    assert_eq!(got.len() / 2, secs(4.0), "B's lead-in plays under A's end");
    let (ra, _, _) = decode_all(&a, "wav");
    assert_eq!(&got[..ra.len()], &ra[..], "A plays sample for sample");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn album_tracks_in_order_stay_gapless() {
    let mut r = rig(false).await;
    let a = wav(secs(2.0), |i| (tone(i, 0.5), 0.0));
    let b = wav(secs(2.0), |i| (0.0, tone(i, 0.5)));
    add(&r, "a", a.clone());
    add(&r, "b", b.clone());
    play_pair(&mut r, tr("a", "al", 1, 2.0), tr("b", "al", 2, 2.0), fixed(1_000)).await;
    let (mut want, _, _) = decode_all(&a, "wav");
    want.extend(decode_all(&b, "wav").0);
    let got = settled_samples(&r.cap, want.len()).await;
    assert_eq!(got, want);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn album_rule_off_crossfades_album_tracks() {
    let mut r = rig(false).await;
    add(&r, "a", wav(secs(2.0), |i| (tone(i, 0.5), 0.0)));
    add(&r, "b", wav(secs(2.0), |i| (0.0, tone(i, 0.5))));
    let s = DspSettings {
        album_gapless: false,
        ..fixed(1_000)
    };
    play_pair(&mut r, tr("a", "al", 1, 2.0), tr("b", "al", 2, 2.0), s).await;
    let got = settled_samples(&r.cap, secs(3.0) * 2).await;
    assert_eq!(got.len() / 2, secs(3.0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_skip_cuts_without_a_fade() {
    let mut r = rig(true).await;
    add(&r, "a", wav(secs(3.0), |i| (tone(i, 0.5), 0.0)));
    let b = wav(secs(1.0), |i| (0.0, tone(i, 0.5) + 0.01));
    add(&r, "b", b.clone());
    r.engine.set_dsp(fixed(2_000));
    r.engine.load(tr("a", "x", 1, 3.0), "ia".into(), 0, true).unwrap();
    while r.cap.len_frames(2) < secs(0.3) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    r.engine.load(tr("b", "y", 1, 1.0), "ib".into(), 0, true).unwrap();
    until(&mut r.events, drained).await;
    let got = settled_samples(&r.cap, 0).await;
    let first_b = (0..got.len() / 2).find(|&i| got[i * 2 + 1] != 0.0).unwrap();
    let after = &got[first_b * 2..];
    assert!(after.chunks(2).all(|f| f[0] == 0.0), "no A under B after the skip");
    assert_eq!(after, &decode_all(&b, "wav").0[..], "B from its start at full level");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ab_loop_wrap_never_crossfades() {
    let mut r = rig(false).await;
    add(&r, "a", wav(secs(2.0), |i| (tone(i, 0.5), 0.0)));
    add(&r, "b", wav(secs(2.0), |i| (0.0, tone(i, 0.5))));
    r.engine.set_dsp(fixed(1_000));
    let key = r.engine.load(tr("a", "x", 1, 2.0), "ia".into(), 0, false).unwrap();
    assert!(r.engine.set_loop(key, Some((500, 1_900))));
    let nk = r.engine.set_next(Some((tr("b", "y", 1, 2.0), "ib".into())), key).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    r.engine.play().unwrap();
    // Many wraps later B still hasn't started.
    while r.cap.len_frames(2) < secs(8.0) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    r.engine.pause();
    let got = r.cap.samples();
    assert!(got.chunks(2).all(|f| f[1] == 0.0), "nothing of B is heard");
    while let Ok(e) = r.events.try_recv() {
        if let EngineEvent::Started { key, .. } = e {
            assert_ne!(key, nk);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leveling_uses_album_gain_in_album_order_and_track_gain_otherwise() {
    let mut r = rig(false).await;
    add(&r, "a", wav(secs(1.0), |i| (tone(i, 0.5), tone(i, 0.5))));
    r.res.info.lock().insert(
        "a".into(),
        TrackAudio {
            gain_db: Some(-6.0),
            album_gain_db: Some(-3.0),
            peak: Some(0.5),
            album_peak: Some(0.6),
            // The server aims where Normal does: its gains play as they are.
            target_lufs: Some(-14.0),
            ..Default::default()
        },
    );
    let s = DspSettings {
        leveling: Leveling::Smart,
        ..Default::default()
    };
    r.engine.set_dsp(s);
    async fn gain_after_load(r: &Rig) -> f32 {
        r.engine.load(tr("a", "al", 1, 1.0), "ia".into(), 0, false).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let g = r.engine.front_gain().unwrap();
            if g != 1.0 || Instant::now() > deadline {
                return g;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    r.engine.set_album_context(Some("al".into()));
    assert!((gain_after_load(&r).await - dsp::db_to_lin(-3.0)).abs() < 1e-6);
    r.engine.set_album_context(None);
    assert!((gain_after_load(&r).await - dsp::db_to_lin(-6.0)).abs() < 1e-6);
    r.engine.set_dsp(DspSettings { leveling: Leveling::Album, ..s });
    assert!((gain_after_load(&r).await - dsp::db_to_lin(-3.0)).abs() < 1e-6);
    // And it's what plays.
    r.engine.set_dsp(DspSettings { leveling: Leveling::Track, ..s });
    r.cap.clear();
    gain_after_load(&r).await;
    r.engine.play().unwrap();
    until(&mut r.events, drained).await;
    let got = settled_samples(&r.cap, secs(1.0) * 2).await;
    let peak = got.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    assert!((peak - 0.5 * dsp::db_to_lin(-6.0)).abs() < 2e-3, "peak {peak}");
}

/// The front song's leveling gain once it's set (1.0 = none yet).
async fn front_gain_set(r: &Rig) -> f32 {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let g = r.engine.front_gain().unwrap_or(1.0);
        if g != 1.0 || Instant::now() > deadline {
            return g;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_song_with_no_loudness_plays_at_the_typical_gain_not_full_level() {
    let r = rig(false).await;
    add(&r, "a", wav(secs(1.0), |i| (tone(i, 0.5), tone(i, 0.5))));
    add(&r, "b", wav(secs(1.0), |i| (tone(i, 0.5), tone(i, 0.5))));
    r.engine.set_dsp(DspSettings { leveling: Leveling::Smart, ..Default::default() });
    // Nothing known yet at all: the built-in guess (moved to Normal's level).
    r.engine.load(tr("b", "y", 1, 1.0), "ib".into(), 0, false).unwrap();
    assert!((front_gain_set(&r).await - dsp::db_to_lin(dsp::DEFAULT_GUESS_DB + TO_NORMAL)).abs() < 1e-6);
    // A song whose data carries the library's typical gain teaches it ...
    r.res.info.lock().insert(
        "a".into(),
        TrackAudio { gain_db: Some(-9.0), guess_db: Some(-12.0), ..Default::default() },
    );
    r.engine.load(tr("a", "x", 1, 1.0), "ia".into(), 0, false).unwrap();
    assert!((front_gain_set(&r).await - dsp::db_to_lin(-9.0 + TO_NORMAL)).abs() < 1e-6);
    // ... and the next song with none plays at it.
    r.engine.load(tr("b", "y", 1, 1.0), "ib".into(), 0, false).unwrap();
    assert!((front_gain_set(&r).await - dsp::db_to_lin(-12.0 + TO_NORMAL)).abs() < 1e-6);
}

/// The front song's leveling gain in dB once it is set and differs from `from`.
async fn front_gain_db_after(r: &Rig, from: f32) -> f32 {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let g = r.engine.front_gain().unwrap_or(1.0);
        if ((g - from).abs() > 1e-6 && (g - 1.0).abs() > 1e-6) || Instant::now() > deadline {
            return 20.0 * g.log10();
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_play_is_leveled_from_the_songs_opening() {
    // The app decodes 12 s ahead, so a song's opening is measured before it's heard.
    let r = rig_ahead(false, 12_000).await;
    // Two songs the server knows nothing about, 20 dB apart.
    add(&r, "loud", wav(secs(10.0), |i| (tone(i, 0.5), tone(i, 0.5))));
    add(&r, "quiet", wav(secs(10.0), |i| (tone(i, 0.05), tone(i, 0.05))));
    r.engine.set_dsp(DspSettings { leveling: Leveling::Smart, ..Default::default() });
    let guess = dsp::db_to_lin(dsp::DEFAULT_GUESS_DB + TO_NORMAL);
    // The loud one (-6.7 LUFS) is turned down to the target, well under the guess.
    r.engine.load(tr("loud", "x", 1, 10.0), "il".into(), 0, false).unwrap();
    let loud = front_gain_db_after(&r, guess).await;
    assert!((loud - (dsp::LoudLevel::Normal.target_lufs() + 6.7)).abs() < 0.3, "{loud}");
    // The quiet one (-26.7 LUFS) is turned up, but only a little past the typical gain.
    r.engine.load(tr("quiet", "y", 1, 10.0), "iq".into(), 0, false).unwrap();
    let quiet = front_gain_db_after(&r, guess).await;
    // Its peak isn't known yet, so it goes no higher than the room that leaves.
    let room = 20.0 * (dsp::PEAK_ROOM / dsp::UNKNOWN_PEAK).log10();
    let want = dsp::DEFAULT_GUESS_DB + dsp::ESTIMATE_MAX_BOOST_DB + TO_NORMAL;
    assert!((quiet - want.min(room)).abs() < 0.01, "{quiet}");
    // Data from the server wins over any estimate.
    let server = TrackAudio { gain_db: Some(-3.0), peak: Some(0.25), ..Default::default() };
    r.res.info.lock().insert("loud".into(), server);
    r.engine.load(tr("loud", "x", 1, 10.0), "il".into(), 0, false).unwrap();
    let want = dsp::db_to_lin(-3.0 + TO_NORMAL);
    assert!((front_gain_set(&r).await - want).abs() < 1e-6);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!((r.engine.front_gain().unwrap() - want).abs() < 1e-6);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_song_skipped_after_enough_of_it_keeps_its_loudness() {
    let mut r = rig(false).await;
    add(&r, "a", wav(secs(60.0), |i| (tone(i, 0.5), tone(i, 0.5))));
    add(&r, "b", wav(secs(1.0), |i| (tone(i, 0.5), tone(i, 0.5))));
    r.engine.load(tr("a", "x", 1, 60.0), "ia".into(), 0, false).unwrap();
    r.engine.play().unwrap();
    // The capture output is unpaced, so 50 s of it go by in a moment.
    let deadline = Instant::now() + Duration::from_secs(20);
    while r.engine.position().map_or(0, |p| p.position_ms) < 50_000 {
        assert!(Instant::now() < deadline, "never got 50 s in");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    // Skipped: the next song replaces it before it ends.
    r.engine.load(tr("b", "y", 1, 1.0), "ib".into(), 0, false).unwrap();
    r.engine.play().unwrap();
    until(&mut r.events, drained).await;
    let got: Vec<_> = r.res.measured.lock().iter().filter(|m| m.0 == "a").cloned().collect();
    assert_eq!(got.len(), 1, "{got:?}");
    assert!((got[0].1 + 6.7).abs() < 0.2, "{got:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_song_skipped_early_keeps_nothing() {
    let mut r = rig(true).await;
    add(&r, "a", wav(secs(60.0), |i| (tone(i, 0.5), tone(i, 0.5))));
    add(&r, "b", wav(secs(1.0), |i| (tone(i, 0.5), tone(i, 0.5))));
    r.engine.load(tr("a", "x", 1, 60.0), "ia".into(), 0, false).unwrap();
    r.engine.play().unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    r.engine.load(tr("b", "y", 1, 1.0), "ib".into(), 0, false).unwrap();
    r.engine.play().unwrap();
    until(&mut r.events, drained).await;
    assert!(r.res.measured.lock().iter().all(|m| m.0 != "a"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_whole_play_measures_the_songs_loudness_and_a_seek_doesnt() {
    let mut r = rig(false).await;
    add(&r, "a", wav(secs(3.0), |i| (tone(i, 0.5), tone(i, 0.5))));
    r.engine.load(tr("a", "x", 1, 3.0), "ia".into(), 0, false).unwrap();
    r.engine.play().unwrap();
    until(&mut r.events, drained).await;
    let got = r.res.measured.lock().clone();
    assert_eq!(got.len(), 1, "{got:?}");
    let (id, lufs, peak) = &got[0];
    assert_eq!(id, "a");
    // A 440 Hz tone at half scale in both channels reads about -6.7 LUFS
    // (the ear filter barely touches 440 Hz).
    assert!((lufs + 6.7).abs() < 0.2, "{lufs}");
    assert!((peak - 0.5).abs() < 0.01, "{peak}");
    // Started part way in: not the whole song, nothing saved.
    r.engine.load(tr("a", "x", 1, 3.0), "ia".into(), 1_000, false).unwrap();
    r.engine.play().unwrap();
    until(&mut r.events, drained).await;
    assert_eq!(r.res.measured.lock().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn preamp_eq_boost_and_limiter_stay_under_full_scale() {
    let mut r = rig(false).await;
    add(&r, "a", wav(secs(1.0), |i| (tone(i, 0.9), tone(i, 0.9))));
    r.engine.set_dsp(DspSettings {
        leveling: Leveling::Smart,
        preamp_db: 12.0,
        limiter: true,
        eq: Some([12.0; dsp::EQ_BANDS]),
        ..Default::default()
    });
    r.engine.load(tr("a", "x", 1, 1.0), "ia".into(), 0, true).unwrap();
    until(&mut r.events, drained).await;
    let got = settled_samples(&r.cap, secs(1.0) * 2).await;
    // The limiter's 1.5 ms delay is flushed at the end: nothing is lost.
    assert_eq!(got.len() / 2, secs(1.0) + 66);
    let peak = got.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    assert!(peak <= dsp::LIMIT_CEILING + 1e-4, "peak {peak}");
    assert!(peak > 0.9, "it's loud, just not clipping ({peak})");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn setting_changes_ramp_without_clicks() {
    let mut r = rig(true).await;
    let amp = 0.2;
    add(&r, "a", wav(secs(3.0), |i| (tone(i, amp), tone(i, amp))));
    let info = TrackAudio { gain_db: Some(0.0), peak: Some(amp), target_lufs: Some(-14.0), ..Default::default() };
    r.res.info.lock().insert("a".into(), info);
    r.engine.set_dsp(DspSettings {
        leveling: Leveling::Smart,
        ..Default::default()
    });
    r.engine.load(tr("a", "x", 1, 3.0), "ia".into(), 0, true).unwrap();
    while r.cap.len_frames(2) < secs(0.8) {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    r.engine.set_dsp(DspSettings {
        leveling: Leveling::Smart,
        preamp_db: 6.0,
        eq: Some([0.0, 0.0, 0.0, 0.0, 6.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
        limiter: true,
        ..Default::default()
    });
    until(&mut r.events, drained).await;
    let got = settled_samples(&r.cap, secs(3.0) * 2).await;
    // A 440 Hz tone moves at most this much per sample at the final level
    // (+6 dB preamp, +6 dB at 500 Hz: under 4x).
    let slope = 2.0 * std::f32::consts::PI * 440.0 / RATE as f32 * amp * 4.0;
    let mut worst = 0.0f32;
    for w in got.chunks(2).collect::<Vec<_>>().windows(2) {
        worst = worst.max((w[1][0] - w[0][0]).abs());
    }
    assert!(worst < slope * 1.2, "a jump of {worst} (limit {slope})");
    // The new level did arrive.
    let end = &got[got.len() - secs(0.2) * 2..];
    let peak = end.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    assert!(peak > amp * 2.5, "peak {peak}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turning_the_limiter_off_on_loud_mid_song_never_clips() {
    let mut r = rig(true).await;
    // A quiet song (-24 LUFS) peaking at full scale: Loud raises it past its
    // peak and the limiter holds the peaks back.
    let amp = 0.9;
    add(&r, "a", wav(secs(3.0), |i| (tone(i, amp), tone(i, amp))));
    let info = TrackAudio { measured_lufs: Some(-24.0), measured_peak: Some(amp), target_lufs: Some(-21.0), ..Default::default() };
    r.res.info.lock().insert("a".into(), info);
    let loud = DspSettings { leveling: Leveling::Smart, level: dsp::LoudLevel::Loud, limiter: true, ..Default::default() };
    r.engine.set_dsp(loud);
    r.engine.load(tr("a", "x", 1, 3.0), "ia".into(), 0, true).unwrap();
    while r.cap.len_frames(2) < secs(0.8) {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    // Off: the song comes down to where its peak fits, at once.
    r.engine.set_dsp(DspSettings { limiter: false, ..loud });
    until(&mut r.events, drained).await;
    let got = settled_samples(&r.cap, secs(3.0) * 2).await;
    let loudest = got.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    assert!(loudest <= dsp::LIMIT_CEILING + 1e-3, "loudest {loudest}");
    let end = &got[got.len() - secs(0.2) * 2..];
    let peak = end.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    assert!((peak - dsp::PEAK_ROOM).abs() < 0.02, "ends at {peak}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turning_the_limiter_on_on_loud_mid_song_never_clips() {
    let mut r = rig(true).await;
    let amp = 0.9;
    add(&r, "a", wav(secs(3.0), |i| (tone(i, amp), tone(i, amp))));
    let info = TrackAudio { measured_lufs: Some(-24.0), measured_peak: Some(amp), target_lufs: Some(-21.0), ..Default::default() };
    r.res.info.lock().insert("a".into(), info);
    // Without the limiter, Loud keeps the song where its peak fits.
    let off = DspSettings { leveling: Leveling::Smart, level: dsp::LoudLevel::Loud, limiter: false, ..Default::default() };
    r.engine.set_dsp(off);
    r.engine.load(tr("a", "x", 1, 3.0), "ia".into(), 0, true).unwrap();
    while r.cap.len_frames(2) < secs(0.8) {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    // On: the song goes up only once the limiter is there to hold its peaks.
    r.engine.set_dsp(DspSettings { limiter: true, ..off });
    until(&mut r.events, drained).await;
    let got = settled_samples(&r.cap, secs(3.0) * 2).await;
    let loudest = got.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    assert!(loudest <= dsp::LIMIT_CEILING + 1e-3, "loudest {loudest}");
    // It did get louder: the peaks now sit at the limiter's ceiling.
    let end = &got[got.len() - secs(0.2) * 2..];
    let peak = end.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    assert!(peak > dsp::PEAK_ROOM + 0.02, "ends at {peak}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn switching_headphone_correction_mid_song_never_jumps_in_level() {
    let mut r = rig(true).await;
    let amp = 0.2;
    add(&r, "a", wav(secs(3.0), |i| (tone(i, amp), tone(i, amp))));
    let info = TrackAudio { gain_db: Some(0.0), peak: Some(amp), target_lufs: Some(-14.0), ..Default::default() };
    r.res.info.lock().insert("a".into(), info);
    // A correction that leaves 440 Hz alone but for its -6 dB preamp, which
    // the song's gain hands back (it has plenty of room).
    let c = dsp::Correction::new(-6.0, &[dsp::PeqFilter { kind: dsp::FilterKind::Peaking, freq: 8_000.0, gain_db: 6.0, q: 1.41 }]);
    r.engine.set_dsp(DspSettings { leveling: Leveling::Smart, correction: Some(c), ..Default::default() });
    r.engine.load(tr("a", "x", 1, 3.0), "ia".into(), 0, true).unwrap();
    while r.cap.len_frames(2) < secs(0.8) {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    r.engine.set_correction_bypass(true);
    while r.cap.len_frames(2) < secs(1.6) {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    r.engine.set_correction_bypass(false);
    until(&mut r.events, drained).await;
    let got = settled_samples(&r.cap, secs(3.0) * 2).await;
    // Corrected or not, it plays at the song's own level: never a burst
    // louder while one gain ramps and the correction has already swapped.
    let left: Vec<f32> = got.chunks(2).map(|f| f[0]).collect();
    let loudest = left.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    assert!(loudest < amp * dsp::db_to_lin(0.5), "loudest {loudest} (song {amp})");
    let end = &left[left.len() - secs(0.2)..];
    let peak = end.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    assert!((peak - amp).abs() < amp * 0.06, "ends at {peak}");
}
