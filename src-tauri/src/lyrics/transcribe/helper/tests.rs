//! The helper's protocol with the worker side on a thread, over pipes, and
//! a fake recognizer behind it. The real binary is started in
//! `tests/speech_helper.rs` (ignored by default).

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use parking_lot::Mutex;

use super::*;
use crate::lyrics::transcribe::engine::Step;
use crate::lyrics::transcribe::lines::Word;

/// Echoes what it was given; blocks on 7 samples, panics on 13, and on 17
/// ignores the cancel until its "process" is ended. On 19 the speech
/// library's own check stops it unless the word times are plain; on 23 it
/// stops either way.
#[derive(Default)]
struct Fake {
    unloads: AtomicUsize,
    /// Set when the helper is ended by force.
    killed: Arc<AtomicBool>,
    /// The models loaded, in order (a new one each time it changes).
    loads: Mutex<Vec<ModelKind>>,
    /// Runs going on in every helper at once, and the most seen.
    busy: Arc<AtomicUsize>,
    most_busy: Arc<AtomicUsize>,
    /// The running helper's error output.
    said: Mutex<Option<Arc<Said>>>,
    /// Whether each run had plain word times.
    plain: Mutex<Vec<bool>>,
    /// Processor threads each separation was given (None: the graphics card).
    sep_threads: Mutex<Vec<Option<usize>>>,
}

impl Recognizer for Fake {
    fn unavailable(&self) -> Option<String> {
        None
    }
    fn transcribe(
        &self,
        model: &Path,
        _kind: ModelKind,
        pcm: &[f32],
        threads: usize,
        hints: &Hints,
        cancel: Stop,
        progress: Progress,
    ) -> Result<Vec<Segment>, RecognizeError> {
        if self.loads.lock().last() != Some(&_kind) {
            progress(engine::Step::Loading);
            self.loads.lock().push(_kind);
        }
        self.plain.lock().push(hints.plain_times);
        if pcm.len() == 23 || (pcm.len() == 19 && !hints.plain_times) {
            if let Some(said) = self.said.lock().as_ref() {
                said.line("whisper.cpp: WHISPER_ASSERT: whisper.cpp:8772: filter_width < a->ne[2]");
            }
            panic!("aborted");
        }
        let n = self.busy.fetch_add(1, Ordering::SeqCst) + 1;
        self.most_busy.fetch_max(n, Ordering::SeqCst);
        let language = if hints.prompt.is_empty() { hints.language.clone() } else { format!("{} [{}]", hints.language, hints.prompt) };
        let res = self.run(model, pcm, threads, &language, cancel, progress);
        self.busy.fetch_sub(1, Ordering::SeqCst);
        res
    }
    fn unload(&self) {
        self.unloads.fetch_add(1, Ordering::SeqCst);
    }
}

impl Fake {
    fn run(&self, model: &Path, pcm: &[f32], threads: usize, language: &str, cancel: Stop, progress: Progress) -> Result<Vec<Segment>, RecognizeError> {
        match pcm.len() {
            17 => {
                while !self.killed.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                panic!("ended by force");
            }
            7 => {
                while !cancel.is_set() {
                    std::thread::sleep(Duration::from_millis(2));
                }
                return Err(RecognizeError::Cancelled);
            }
            13 => panic!("the speech library fell over"),
            _ => {}
        }
        if model.ends_with("missing.bin") {
            return Err(RecognizeError::Failed("model didn't load".into()));
        }
        progress(engine::Step::Percent(10));
        progress(engine::Step::Percent(10));
        progress(engine::Step::Percent(50));
        let text = format!("{} {} {threads} {language}", model.display(), pcm.iter().sum::<f32>());
        Ok(vec![Segment { words: vec![Word { start_ms: 0, end_ms: 10, text }], sure: None }])
    }
}

#[derive(Default)]
struct Launches {
    started: AtomicUsize,
    ended: Arc<AtomicUsize>,
    /// The most helpers alive at once.
    most_alive: AtomicUsize,
    lowest: Arc<Mutex<Vec<bool>>>,
    /// Whether each helper was allowed the graphics card.
    gpu: Mutex<Vec<bool>>,
    /// Answer with something that isn't the protocol.
    garbage: AtomicBool,
}

/// Each stereo frame's average for the "vocals"; 13 frames crash it.
impl Separator for Fake {
    fn vocals(&self, _: &Path, song: &[f32], threads: Option<usize>, stop: Stop, progress: Progress) -> Result<Vec<f32>, VoiceError> {
        self.sep_threads.lock().push(threads);
        if song.len() == 26 {
            panic!("the graphics card fell over");
        }
        if stop.is_set() {
            return Err(VoiceError::Cancelled);
        }
        progress(Step::Percent(50));
        Ok(song.chunks(2).map(|f| (f[0] + f[1]) / 2.0).collect())
    }
}

struct ThreadLaunch {
    rec: Arc<Fake>,
    n: Arc<Launches>,
}

struct ThreadProcess(Arc<AtomicUsize>, Arc<AtomicBool>);

impl WorkerProcess for ThreadProcess {
    fn kill(&mut self) {
        self.1.store(true, Ordering::SeqCst);
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl Launch for ThreadLaunch {
    fn launch_with(&self, lowest: bool, gpu: bool) -> io::Result<Worker> {
        self.n.gpu.lock().push(gpu);
        self.launch(lowest)
    }

    fn launch(&self, _lowest: bool) -> io::Result<Worker> {
        let started = self.n.started.fetch_add(1, Ordering::SeqCst) + 1;
        let alive = started - self.n.ended.load(Ordering::SeqCst);
        self.n.most_alive.fetch_max(alive, Ordering::SeqCst);
        self.rec.killed.store(false, Ordering::SeqCst);
        let (req_r, req_w) = io::pipe()?;
        let (rep_r, mut rep_w) = io::pipe()?;
        if self.n.garbage.load(Ordering::SeqCst) {
            rep_w.write_all(b"Hello! This is not a frame.\n")?;
            drop(req_r);
        } else {
            let rec = self.rec.clone();
            let sep: Arc<dyn Separator> = self.rec.clone();
            let lowest = self.n.lowest.clone();
            std::thread::spawn(move || {
                let _ = worker::serve(Box::new(req_r), Box::new(rep_w), rec, Some(sep), &|l| lowest.lock().push(l));
            });
        }
        let said: Arc<Said> = Arc::default();
        *self.rec.said.lock() = Some(said.clone());
        Ok(Worker { input: Box::new(req_w), output: Box::new(rep_r), process: Box::new(ThreadProcess(self.n.ended.clone(), self.rec.killed.clone())), said })
    }
}

struct Fx {
    helper: Arc<Helper>,
    rec: Arc<Fake>,
    n: Arc<Launches>,
    light: Arc<AtomicBool>,
}

fn fx_only(idle: Duration, only: Option<ModelKind>) -> Fx {
    let rec = Arc::new(Fake::default());
    let n = Arc::new(Launches::default());
    let light = Arc::new(AtomicBool::new(true));
    let l = light.clone();
    let mut helper =
        Helper::new(Arc::new(ThreadLaunch { rec: rec.clone(), n: n.clone() }), Arc::new(move || l.load(Ordering::SeqCst)), idle);
    if let Some(k) = only {
        helper = helper.only(k);
    }
    Fx { helper: Arc::new(helper), rec, n, light }
}

fn fx(idle: Duration) -> Fx {
    fx_only(idle, None)
}

fn run_kind(h: &dyn Recognizer, kind: ModelKind, pcm: &[f32], cancel: Stop) -> (Result<Vec<Segment>, RecognizeError>, Vec<Step>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = seen.clone();
    let res = h.transcribe(Path::new("m/small.bin"), kind, pcm, 2, &Hints::english(), cancel, Arc::new(move |p| s.lock().push(p)));
    let seen = seen.lock().clone();
    (res, seen)
}

fn run(h: &Helper, pcm: &[f32], cancel: Stop) -> (Result<Vec<Segment>, RecognizeError>, Vec<Step>) {
    run_kind(h, ModelKind::Small, pcm, cancel)
}

fn never() -> Stop {
    Stop::new()
}

fn wait_for(what: &str, f: impl Fn() -> bool) {
    for _ in 0..500 {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for {what}");
}

fn text(r: Result<Vec<Segment>, RecognizeError>) -> String {
    r.unwrap()[0].words[0].text.clone()
}

#[test]
fn the_helper_never_starts_a_program_found_on_path() {
    for exe in ["", "platter"] {
        let l = ProcessLaunch { exe: std::path::PathBuf::from(exe) };
        assert!(l.launch(false).is_err(), "{exe:?}");
    }
}

#[test]
fn a_run_goes_through_the_helper_and_back() {
    let f = fx(IDLE_EXIT);
    assert!(!f.helper.running(), "nothing starts before work arrives");
    let (res, progress) = run(&f.helper, &[0.25, 0.5, 1.0], never());
    assert_eq!(text(res), "m/small.bin 1.75 2 en");
    assert_eq!(progress, vec![Step::Loading, Step::Percent(10), Step::Percent(50)], "each step once, loading first");
    // The second run uses the same helper.
    f.light.store(false, Ordering::SeqCst);
    let (res, _) = run(&f.helper, &[1.0], never());
    assert_eq!(text(res), "m/small.bin 1 2 en");
    assert_eq!(f.n.started.load(Ordering::SeqCst), 1);
    assert_eq!(*f.n.lowest.lock(), vec![true, false], "Light runs lowest, the others below normal");
    // A failure is just that run's.
    let res = f.helper.transcribe(Path::new("missing.bin"), ModelKind::Small, &[1.0], 2, &Hints::english(), never(), Arc::new(|_| {}));
    assert_eq!(res.unwrap_err(), RecognizeError::Failed("model didn't load".into()));
    assert!(f.helper.running() && !f.helper.crashed_too_often());
}

#[test]
fn the_check_lane_runs_only_the_small_model() {
    let lane = fx_only(IDLE_EXIT, Some(ModelKind::Small));
    assert_eq!(text(run(&lane.helper, &[1.0], never()).0), "m/small.bin 1 2 en");
    let res = run_kind(&*lane.helper, ModelKind::Medium, &[1.0], never()).0;
    assert!(matches!(res, Err(RecognizeError::Failed(_))), "{res:?}");
    assert_eq!(*lane.rec.loads.lock(), vec![ModelKind::Small], "the medium model was never loaded");
    assert!(!lane.helper.crashed_too_often());
}

#[test]
fn the_check_lane_ends_when_idle() {
    let lane = fx_only(Duration::from_millis(40), Some(ModelKind::Small));
    run(&lane.helper, &[1.0], never()).0.unwrap();
    assert!(lane.helper.running());
    wait_for("the lane to end", || !lane.helper.running());
    assert_eq!(lane.n.ended.load(Ordering::SeqCst), 1);
}

#[test]
fn a_priority_run_is_wanted_while_it_waits_and_uses_the_same_helper() {
    let f = fx(IDLE_EXIT);
    let check = f.helper.priority();
    let batch = never();
    let long = {
        let (h, stop) = (f.helper.clone(), batch.clone());
        std::thread::spawn(move || run_kind(&*h, ModelKind::Medium, &[0.0; 7], stop).0)
    };
    wait_for("the batch song", || f.rec.busy.load(Ordering::SeqCst) == 1);
    assert!(!f.helper.wanted());
    let waiting = std::thread::spawn(move || text(run_kind(&*check, ModelKind::Medium, &[1.0], never()).0));
    wait_for("the check to be waiting", || f.helper.wanted());
    // What the queue does when a check is wanted: the batch song gives way.
    batch.give_way();
    assert_eq!(long.join().unwrap().unwrap_err(), RecognizeError::Cancelled);
    assert_eq!(waiting.join().unwrap(), "m/small.bin 1 2 en");
    assert!(!f.helper.wanted());
    assert_eq!(f.n.started.load(Ordering::SeqCst), 1, "one helper");
    assert_eq!(*f.rec.loads.lock(), vec![ModelKind::Medium], "loaded once");
    assert_eq!(f.rec.most_busy.load(Ordering::SeqCst), 1, "never two runs at once");
}

#[test]
fn a_run_stopped_now_ends_a_helper_that_doesnt_stop() {
    let f = fx(IDLE_EXIT);
    let stop = never();
    let s = stop.clone();
    let started = std::time::Instant::now();
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        s.now();
    });
    let (res, _) = run(&f.helper, &[0.0; 17], stop);
    stopper.join().unwrap();
    assert_eq!(res.unwrap_err(), RecognizeError::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(3), "within about a second: {:?}", started.elapsed());
    assert!(!f.helper.running(), "ended");
    assert!(!f.helper.crashed_too_often());
    assert_eq!(f.n.ended.load(Ordering::SeqCst), 1);
    // The next run starts a new one; never two at once.
    assert_eq!(text(run(&f.helper, &[1.0], never()).0), "m/small.bin 1 2 en");
    assert_eq!(f.n.most_alive.load(Ordering::SeqCst), 1);
}

#[test]
fn a_long_song_round_trips() {
    let f = fx(IDLE_EXIT);
    // Four minutes of audio.
    let pcm: Vec<f32> = (0..16_000 * 240).map(|i| if i % 2 == 0 { 0.5 } else { -0.5 }).collect();
    let (res, _) = run(&f.helper, &pcm, never());
    assert_eq!(text(res), "m/small.bin 0 2 en");
}

#[test]
fn cancel_stops_the_run_and_keeps_the_helper() {
    let f = fx(IDLE_EXIT);
    let cancel = never();
    let c = cancel.clone();
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(60));
        c.give_way();
    });
    let (res, _) = run(&f.helper, &[0.0; 7], cancel);
    stopper.join().unwrap();
    assert_eq!(res.unwrap_err(), RecognizeError::Cancelled);
    assert!(f.helper.running());
    // Already cancelled: nothing is sent.
    let gone = never();
    gone.give_way();
    assert_eq!(run(&f.helper, &[1.0], gone).0.unwrap_err(), RecognizeError::Cancelled);
    // A cancel that came late doesn't stop the next run.
    assert_eq!(text(run(&f.helper, &[1.0], never()).0), "m/small.bin 1 2 en");
    assert_eq!(f.n.started.load(Ordering::SeqCst), 1);
}

#[test]
fn a_crash_fails_that_run_and_the_next_one_starts_a_new_helper() {
    let f = fx(IDLE_EXIT);
    assert_eq!(run(&f.helper, &[0.0; 13], never()).0.unwrap_err(), RecognizeError::Crashed);
    assert!(!f.helper.running());
    assert_eq!(f.n.ended.load(Ordering::SeqCst), 1);
    assert_eq!(text(run(&f.helper, &[1.0], never()).0), "m/small.bin 1 2 en");
    assert_eq!(f.n.started.load(Ordering::SeqCst), 2);
    assert!(!f.helper.crashed_too_often());
    // Two more and background work should stop.
    run(&f.helper, &[0.0; 13], never()).0.unwrap_err();
    assert!(!f.helper.crashed_too_often());
    run(&f.helper, &[0.0; 13], never()).0.unwrap_err();
    assert!(f.helper.crashed_too_often());
}

#[test]
fn the_speech_librarys_own_stop_hears_the_song_again_without_head_timing_and_keeps_the_card() {
    let rec = Arc::new(Fake::default());
    let n = Arc::new(Launches::default());
    let gpu = gpu_with_card();
    let helper = Helper::new(Arc::new(ThreadLaunch { rec: rec.clone(), n: n.clone() }), Arc::new(|| false), Duration::from_secs(60)).with_gpu(gpu.clone());
    // The word timing step stops the helper: the song is heard again with plain times.
    assert_eq!(text(run(&helper, &[0.0; 19], never()).0), "m/small.bin 0 2 en");
    assert_eq!(*rec.plain.lock(), vec![false, true]);
    assert!(gpu.active().is_some(), "not the card's fault");
    assert_eq!(*n.gpu.lock(), vec![true, true]);
    assert!(!helper.crashed_too_often());
    // The next song has the timing again.
    run(&helper, &[1.0], never()).0.unwrap();
    assert_eq!(rec.plain.lock().last(), Some(&false));
    // Stopped both ways: that song fails as a crash (still not the card's).
    assert_eq!(run(&helper, &[0.0; 23], never()).0, Err(RecognizeError::Crashed));
    assert!(gpu.active().is_some());
    run(&helper, &[0.0; 23], never()).0.unwrap_err();
    run(&helper, &[0.0; 23], never()).0.unwrap_err();
    assert!(helper.crashed_too_often());
}

#[test]
fn the_check_line_is_found_in_the_error_output_and_waited_for() {
    let said = Said::reading();
    said.line("ggml_metal_init: found device");
    assert_eq!(said.check(Duration::ZERO), None);
    let s = said.clone();
    let late = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        s.line("whisper.cpp:8772: WHISPER_ASSERT: filter_width < a->ne[2]");
        s.ended();
    });
    // Its last lines arrive a moment after its output ends.
    assert_eq!(said.check(Duration::from_secs(5)).as_deref(), Some("WHISPER_ASSERT: filter_width < a->ne[2]"));
    late.join().unwrap();
    // A helper that never says anything doesn't hold the run up.
    let started = std::time::Instant::now();
    assert_eq!(Said::default().check(Duration::from_secs(5)), None);
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn something_that_isnt_the_helper_counts_as_a_crash() {
    let f = fx(IDLE_EXIT);
    f.n.garbage.store(true, Ordering::SeqCst);
    assert_eq!(run(&f.helper, &[1.0], never()).0.unwrap_err(), RecognizeError::Crashed);
    assert!(!f.helper.running());
}

#[test]
fn the_helper_ends_after_a_while_without_work() {
    let f = fx(Duration::from_millis(60));
    run(&f.helper, &[1.0], never()).0.unwrap();
    Recognizer::unload(&*f.helper);
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(f.rec.unloads.load(Ordering::SeqCst), 1, "the model is freed at once");
    assert!(f.helper.running(), "the helper itself stays a moment");
    // The fake's exit count can land a moment after running() turns false on a busy machine.
    for _ in 0..200 {
        if !f.helper.running() && f.n.ended.load(Ordering::SeqCst) == 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!f.helper.running());
    assert_eq!(f.n.ended.load(Ordering::SeqCst), 1);
    // Work again: a new one.
    run(&f.helper, &[1.0], never()).0.unwrap();
    assert_eq!(f.n.started.load(Ordering::SeqCst), 2);
    assert!(!f.helper.crashed_too_often());
}

#[test]
fn unload_without_a_helper_starts_nothing() {
    let f = fx(IDLE_EXIT);
    Recognizer::unload(&*f.helper);
    assert_eq!(f.n.started.load(Ordering::SeqCst), 0);
}

// ---------------------------------------------------------------- graphics card

fn gpu_with_card() -> Arc<crate::lyrics::transcribe::gpu::Gpu> {
    use crate::lyrics::transcribe::gpu::{Device, DeviceKind, Gpu};
    let g = Gpu::new(Arc::new(|| vec![Device { index: 0, name: "Test GPU".into(), kind: DeviceKind::Discrete, memory: 8 << 30 }]));
    g.wait(Duration::from_secs(5));
    g
}

#[test]
fn the_helper_gets_the_graphics_card_and_moves_to_the_processor_after_a_crash_on_it() {
    let rec = Arc::new(Fake::default());
    let n = Arc::new(Launches::default());
    let gpu = gpu_with_card();
    let helper = Helper::new(Arc::new(ThreadLaunch { rec, n: n.clone() }), Arc::new(|| false), Duration::from_secs(60)).with_gpu(gpu.clone());
    assert!(run(&helper, &[1.0], never()).0.is_ok());
    assert_eq!(*n.gpu.lock(), vec![true]);
    // The speech library falls over on the card: that run fails...
    assert_eq!(run(&helper, &[0.0; 13], never()).0, Err(RecognizeError::Crashed));
    assert!(gpu.active().is_none(), "the card isn't used again this session");
    // ...and the next helper runs on the processor.
    assert!(run(&helper, &[1.0], never()).0.is_ok());
    assert_eq!(*n.gpu.lock(), vec![true, false]);
}

#[test]
fn turning_the_graphics_card_off_starts_a_fresh_helper_on_the_processor() {
    use crate::lyrics::transcribe::gpu::GpuMode;
    let rec = Arc::new(Fake::default());
    let n = Arc::new(Launches::default());
    let gpu = gpu_with_card();
    let helper = Helper::new(Arc::new(ThreadLaunch { rec, n: n.clone() }), Arc::new(|| false), Duration::from_secs(60)).with_gpu(gpu.clone());
    assert!(run(&helper, &[1.0], never()).0.is_ok());
    assert!(run(&helper, &[1.0], never()).0.is_ok());
    assert_eq!(*n.gpu.lock(), vec![true], "one helper while nothing changes");
    gpu.set_mode(GpuMode::Off);
    assert!(run(&helper, &[1.0], never()).0.is_ok());
    assert_eq!(*n.gpu.lock(), vec![true, false]);
    assert_eq!(n.ended.load(Ordering::SeqCst), 1, "the one on the card was stopped");
}

#[test]
fn without_a_card_helpers_never_get_the_graphics_card() {
    let f = fx(Duration::from_secs(60));
    assert!(run(&f.helper, &[1.0], never()).0.is_ok());
    assert_eq!(*f.n.gpu.lock(), vec![false]);
}

#[test]
fn the_voice_is_separated_in_the_helper_and_comes_back() {
    let f = fx(Duration::from_secs(60));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = seen.clone();
    let v = f.helper.vocals(Path::new("v.safetensors"), &[1.0, 3.0, 0.5, 0.5], None, never(), Arc::new(move |p| s.lock().push(p))).unwrap();
    assert_eq!(v, vec![2.0, 0.5]);
    // On the processor with this many threads.
    f.helper.vocals(Path::new("v.safetensors"), &[1.0, 1.0], Some(4), never(), Arc::new(|_| {})).unwrap();
    assert_eq!(*f.rec.sep_threads.lock(), vec![None, Some(4)]);
    assert_eq!(*seen.lock(), vec![Step::Percent(50)]);
    // The same helper transcribes next.
    assert!(run(&f.helper, &[1.0], never()).0.is_ok());
    assert_eq!(f.n.started.load(Ordering::SeqCst), 1);
}

#[test]
fn a_crash_while_separating_keeps_transcription_on_the_card() {
    let rec = Arc::new(Fake::default());
    let n = Arc::new(Launches::default());
    let gpu = gpu_with_card();
    let helper = Helper::new(Arc::new(ThreadLaunch { rec, n: n.clone() }), Arc::new(|| false), Duration::from_secs(60)).with_gpu(gpu.clone());
    for _ in 0..CRASH_LIMIT {
        assert_eq!(helper.vocals(Path::new("v"), &[0.0; 26], None, never(), Arc::new(|_| {})), Err(VoiceError::Crashed));
    }
    assert!(gpu.active().is_some(), "the speech model keeps the card");
    assert!(!helper.crashed_too_often(), "and isn't blamed for it");
    assert!(run(&helper, &[1.0], never()).0.is_ok());
    assert_eq!(n.gpu.lock().last(), Some(&true));
}

#[test]
fn a_cancelled_separation_says_so() {
    let f = fx(Duration::from_secs(60));
    let stop = Stop::new();
    stop.give_way();
    assert_eq!(f.helper.vocals(Path::new("v"), &[1.0, 1.0], None, stop, Arc::new(|_| {})), Err(VoiceError::Cancelled));
}
