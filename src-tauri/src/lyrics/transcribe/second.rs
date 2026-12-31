//! A second listener: a bigger speech model that gets more of the words
//! right but can't say when they're sung or how sure it is. The first model
//! still hears the song for the times. For each piece of the song the second
//! one's words are put on those times, and a phrase counts as sure by how
//! much of it both heard.
//!
//! It runs in a small program of its own ([`Program`], the `hear` folder),
//! started for each song and ended with it. Without the program or its
//! model, or when it fails, the first model's words stand.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::align;
use super::engine::Stop;
use super::lines::{Segment, Word};
use super::model::ModelSpec;
use super::pieces;

/// Which size of its model a device uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Size {
    /// For a graphics card.
    Full,
    /// Squeezed smaller, for a processor.
    Compact,
}

/// Qwen3-ASR 1.7B (Apache-2.0) as GGUF, pinned to one commit of the
/// repository that hosts the conversion and checked against its SHA-256.
pub fn catalogue() -> Vec<ModelSpec<Size>> {
    let spec = |kind, file: &str, size, sha: &str| ModelSpec {
        kind,
        file: file.to_owned(),
        url: format!("https://huggingface.co/handy-computer/Qwen3-ASR-1.7B-gguf/resolve/0e0a596e3959c3f3f2ab7d443a5b6f0f4a4bba6f/{file}"),
        size,
        sha256: sha.to_owned(),
    };
    vec![
        spec(Size::Full, "Qwen3-ASR-1.7B-Q8_0.gguf", 2_185_030_624, "9a0d81792dfea2d5f278b8a63deb3ea6e02139ce42c2301f32ea19c4f77526b7"),
        spec(Size::Compact, "Qwen3-ASR-1.7B-Q4_K_M.gguf", 1_319_830_496, "b7afe3674f653fa84f712ed2440353c6e7cf7f93697fef76b05a26538b24844e"),
    ]
}

/// A piece of the song's words, or None when they couldn't be had.
pub type Told = Option<String>;

/// What to hear.
pub struct Ask<'a> {
    pub model: &'a Path,
    /// The whole mix, 16 kHz mono.
    pub pcm: &'a [f32],
    pub pieces: &'a [(u32, u32)],
    pub threads: usize,
    pub gpu: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecondError {
    Cancelled,
    /// Not enough memory free for its model.
    NoRoom,
    Failed(String),
}

/// Something that writes down each piece's words.
pub trait SecondEar: Send + Sync {
    /// It can run here.
    fn ready(&self) -> bool;
    /// Blocking. `heard` is told how many pieces are done.
    fn hear(&self, ask: &Ask, stop: &Stop, heard: &dyn Fn(usize)) -> Result<Vec<Told>, SecondError>;
}

/// The song's words: `told` by the second listener on the times the first
/// one `heard`. A piece where nobody was heard singing stays empty, so words
/// made up over music aren't shown.
pub fn agree(at: &[(u32, u32)], heard: Vec<Segment>, told: &[Told]) -> Vec<Segment> {
    let mut out = Vec::new();
    for (i, first) in pieces::split(at, heard).into_iter().enumerate() {
        let (from, to) = at[i];
        let Some(text) = told.get(i).cloned().flatten() else {
            out.extend(first);
            continue;
        };
        let shifted: Vec<Segment> = first.iter().map(|s| moved(s, |ms| ms.saturating_sub(from))).collect();
        let words = align::agree(&text, &shifted, to.saturating_sub(from));
        if words.is_empty() {
            out.extend(first);
        } else {
            out.extend(words.iter().map(|s| Segment { sure: s.sure.map(sureness), ..moved(s, |ms| ms.saturating_add(from)) }));
        }
    }
    out
}

fn moved(s: &Segment, f: impl Fn(u32) -> u32) -> Segment {
    let words = s.words.iter().map(|w| Word { start_ms: f(w.start_ms), end_ms: f(w.end_ms), text: w.text.clone() }).collect();
    Segment { words, sure: s.sure }
}

/// How sure a phrase is, from the share of its words both heard: under half
/// it shows as a guess.
fn sureness(both: f32) -> f32 {
    if both < 0.5 { super::lines::UNSURE + both * 0.68 } else { super::lines::GUESS + (both - 0.5) * 0.6 }
}

/// The program's request line; the song's samples follow it.
#[derive(serde::Serialize)]
struct Request<'a> {
    model: &'a Path,
    threads: usize,
    gpu: bool,
    lowest: bool,
    pieces: &'a [(u32, u32)],
    samples: usize,
}

/// One line of its answer.
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
enum Say {
    On(String),
    Piece(Told),
    Done,
    NoRoom,
    Failed(String),
}

/// The longest answer line read.
const LONGEST_LINE: u64 = 1 << 20;

fn ask(to: &mut impl Write, a: &Ask, lowest: bool) -> io::Result<()> {
    let r = Request { model: a.model, threads: a.threads, gpu: a.gpu, lowest, pieces: a.pieces, samples: a.pcm.len() };
    serde_json::to_writer(&mut *to, &r)?;
    to.write_all(b"\n")?;
    for part in a.pcm.chunks(CHUNK) {
        to.write_all(&part.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<u8>>())?;
    }
    to.flush()
}

/// Samples written at a time.
const CHUNK: usize = 16 * 1024;

fn answers(from: impl Read, pieces: usize, heard: &dyn Fn(usize)) -> Result<Vec<Told>, SecondError> {
    let mut from = BufReader::new(from);
    let mut out = Vec::new();
    loop {
        let mut line = Vec::new();
        let n = from.by_ref().take(LONGEST_LINE).read_until(b'\n', &mut line).map_err(|e| SecondError::Failed(e.to_string()))?;
        if n == 0 {
            return Err(SecondError::Failed("it stopped unexpectedly".into()));
        }
        match serde_json::from_slice(&line) {
            Ok(Say::On(what)) => tracing::info!("the second listener runs on {what}"),
            Ok(Say::Piece(p)) if out.len() < pieces => {
                out.push(p);
                heard(out.len());
            }
            Ok(Say::Done) if out.len() == pieces => return Ok(out),
            Ok(Say::NoRoom) => return Err(SecondError::NoRoom),
            Ok(Say::Failed(m)) => return Err(SecondError::Failed(m)),
            Ok(Say::Done | Say::Piece(_)) => return Err(SecondError::Failed("the wrong number of pieces came back".into())),
            Err(e) => return Err(SecondError::Failed(format!("an answer made no sense: {e}"))),
        }
    }
}

/// The program next to Platter's own.
pub struct Program {
    exe: Option<PathBuf>,
    /// Whether to run at the lowest priority ("Processor use" is Light).
    lowest: Arc<dyn Fn() -> bool + Send + Sync>,
}

const NAME: &str = if cfg!(windows) { "platter-hear.exe" } else { "platter-hear" };
/// How often a run looks for a stop.
const LOOK: Duration = Duration::from_millis(100);

impl Program {
    /// Next to this program's file, never looked up on PATH.
    pub fn here(lowest: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        let exe = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.join(NAME))).filter(|p| p.is_absolute() && p.is_file());
        Self { exe, lowest }
    }

    pub fn at(exe: PathBuf) -> Self {
        Self { exe: Some(exe), lowest: Arc::new(|| false) }
    }
}

impl SecondEar for Program {
    fn ready(&self) -> bool {
        self.exe.is_some()
    }

    fn hear(&self, a: &Ask, stop: &Stop, heard: &dyn Fn(usize)) -> Result<Vec<Told>, SecondError> {
        let failed = |e: io::Error| SecondError::Failed(e.to_string());
        let exe = self.exe.as_ref().ok_or_else(|| SecondError::Failed("the program isn't here".into()))?;
        let lowest = (self.lowest)();
        let mut cmd = Command::new(exe);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        crate::platform::cpu::lower_command(&mut cmd, lowest);
        let mut child = cmd.spawn().map_err(failed)?;
        crate::platform::cpu::lower_child(&child, lowest);
        let id = child.id();
        crate::platform::cpu::helper_started(id);
        let (input, output, errors) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
        let child = Arc::new(Mutex::new(child));
        let over = Arc::new(AtomicBool::new(false));
        let res = std::thread::scope(|s| {
            if let Some(errors) = errors {
                s.spawn(move || {
                    for line in BufReader::new(errors).lines().map_while(Result::ok) {
                        tracing::debug!(target: "speech_helper", "{line}");
                    }
                });
            }
            // Ending the program is what stops it.
            let (c, o) = (child.clone(), over.clone());
            s.spawn(move || {
                while !o.load(Ordering::SeqCst) {
                    if stop.is_set() {
                        let _ = c.lock().unwrap_or_else(|e| e.into_inner()).kill();
                        return;
                    }
                    std::thread::sleep(LOOK);
                }
            });
            // Written on the side: it may answer (or stop) before it has read
            // everything. The input stays open until the words are here: the
            // program ends when it closes, so it never outlives Platter.
            let song = input.map(|mut input| {
                s.spawn(move || {
                    if let Err(e) = ask(&mut input, a, lowest) {
                        tracing::debug!("the second listener didn't take the whole song: {e}");
                    }
                    input
                })
            });
            let res = match output {
                Some(output) => answers(output, a.pieces.len(), heard),
                None => Err(SecondError::Failed("no way to talk to it".into())),
            };
            over.store(true, Ordering::SeqCst);
            // Done or not, it has nothing left to do.
            let _ = child.lock().unwrap_or_else(|e| e.into_inner()).kill();
            drop(song);
            res
        });
        let _ = child.lock().unwrap_or_else(|e| e.into_inner()).wait();
        crate::platform::cpu::helper_ended(id);
        if stop.is_set() { Err(SecondError::Cancelled) } else { res }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heard(at: u32, text: &str, sure: f32) -> Segment {
        let words = text.split(' ').enumerate().map(|(i, w)| Word { start_ms: at + i as u32 * 400, end_ms: at + i as u32 * 400 + 300, text: format!(" {w}") }).collect();
        Segment { words, sure: Some(sure) }
    }

    fn text(s: &[Segment]) -> String {
        s.iter().flat_map(|s| s.words.iter().map(|w| w.text.trim())).collect::<Vec<_>>().join(" ")
    }

    const AT: [(u32, u32); 3] = [(0, 20_000), (20_000, 40_000), (40_000, 60_000)];

    #[test]
    fn each_piece_takes_the_second_listeners_words_and_the_firsts_times() {
        let first = vec![heard(1000, "lanterns on the harbor wall", 0.8), heard(21_000, "goats are coming home", 0.8)];
        let got = agree(&AT, first, &[Some("Lanterns on the harbour wall.".into()), Some("Boats are coming home.".into()), None]);
        assert_eq!(text(&got), "Lanterns on the harbour wall. Boats are coming home.");
        assert_eq!(got[0].words[0].start_ms, 1000);
        assert_eq!(got[1].words[1].start_ms, 21_400);
        assert!(got.iter().all(|s| s.sure.unwrap() >= super::super::lines::GUESS), "{got:?}");
    }

    #[test]
    fn words_over_music_nobody_was_heard_singing_to_are_left_out() {
        let got = agree(&AT, vec![heard(1000, "only here", 0.9)], &[Some("Only here.".into()), Some("Thanks for watching.".into()), Some("Hello.".into())]);
        assert_eq!(text(&got), "Only here.");
    }

    #[test]
    fn a_piece_without_an_answer_keeps_what_was_heard() {
        let first = vec![heard(1000, "first of all", 0.9), heard(21_000, "second of all", 0.6)];
        assert_eq!(agree(&AT, first.clone(), &[None, None, None]), first);
        assert_eq!(agree(&AT, first.clone(), &[]), first);
        // Nothing in common to put the words by.
        assert_eq!(agree(&AT, first.clone(), &[Some("Red green blue.".into()), None, None]), first);
    }

    #[test]
    fn a_phrase_few_words_of_were_heard_by_both_is_a_guess() {
        let got = agree(&AT, vec![heard(1000, "a b c d sailing", 0.9)], &[Some("Every evening we went sailing.".into())]);
        let sure = got[0].sure.unwrap();
        assert!((super::super::lines::UNSURE..super::super::lines::GUESS).contains(&sure), "{sure}");
    }

    fn say(lines: &str, pieces: usize) -> Result<Vec<Told>, SecondError> {
        answers(lines.as_bytes(), pieces, &|_| {})
    }

    #[test]
    fn answers_are_read_in_order() {
        assert_eq!(say("{\"on\":\"CPU\"}\n{\"piece\":\"la\"}\n{\"piece\":null}\n\"done\"\n", 2), Ok(vec![Some("la".into()), None]));
    }

    #[test]
    fn too_little_memory_is_told_apart() {
        assert_eq!(say("\"noRoom\"\n", 1), Err(SecondError::NoRoom));
    }

    #[test]
    fn trouble_in_the_program_is_an_error() {
        for (lines, pieces) in [
            ("", 1),
            ("{\"piece\":\"la\"}\n", 1),
            ("\"done\"\n", 1),
            ("{\"piece\":\"a\"}\n{\"piece\":\"b\"}\n\"done\"\n", 1),
            ("{\"failed\":\"no memory\"}\n", 1),
            ("Segmentation fault\n", 1),
        ] {
            assert!(matches!(say(lines, pieces), Err(SecondError::Failed(_))), "{lines}");
        }
    }

    #[test]
    fn a_missing_program_is_an_error() {
        let a = Ask { model: Path::new("m"), pcm: &[], pieces: &AT, threads: 1, gpu: false };
        let none = Program { exe: None, lowest: Arc::new(|| false) };
        assert!(!none.ready());
        assert!(matches!(none.hear(&a, &Stop::new(), &|_| {}), Err(SecondError::Failed(_))));
        assert!(matches!(Program::at("/nowhere/platter-hear".into()).hear(&a, &Stop::new(), &|_| {}), Err(SecondError::Failed(_))));
    }

    /// A program that never answers is ended when the song is given up on.
    #[cfg(unix)]
    #[test]
    fn a_stop_ends_the_program() {
        let stop = Stop::new();
        stop.now();
        let started = std::time::Instant::now();
        let pcm = vec![0.0; 200_000];
        let a = Ask { model: Path::new("m"), pcm: &pcm, pieces: &AT, threads: 1, gpu: false };
        // `yes` writes for ever and never reads; `sleep` with no time ends at once.
        for exe in ["/usr/bin/yes", "/bin/sleep"] {
            if Path::new(exe).is_file() {
                assert_eq!(Program::at(exe.into()).hear(&a, &stop, &|_| {}), Err(SecondError::Cancelled));
            }
        }
        assert!(started.elapsed() < Duration::from_secs(20));
    }
}
