//! Platter's second listener. Platter starts it for one song, writes the
//! request and the song's sound to its input, and reads the words back piece
//! by piece. Ending it is how a song is given up on.
//!
//! Input: one line of JSON ([`Ask`]), then `samples` 32-bit little-endian
//! floats (16 kHz mono). Output: one line of JSON per piece ([`Say`]) in
//! order, then `done`; or `failed` with the reason. Platter keeps the input
//! open until it has the words: when it closes, Platter is gone or done with
//! this, and the program ends.

use std::io::{self, BufRead, Read, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use transcribe_cpp::{Backend, DeviceType, Error, Model, ModelOptions, RunOptions, SessionOptions};

/// The longest song read: three hours.
const MOST_SAMPLES: usize = 3 * 3600 * RATE;
const RATE: usize = 16_000;

#[derive(Debug, Deserialize)]
struct Ask {
    model: PathBuf,
    /// 0: the library's own choice.
    threads: i32,
    /// The graphics card may be used.
    gpu: bool,
    /// The lowest priority, not only a low one.
    #[serde(default)]
    lowest: bool,
    /// Where each piece starts and ends (ms).
    pieces: Vec<(u32, u32)>,
    samples: usize,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Say {
    /// What the model runs on.
    On(String),
    /// The next piece's words. None: it couldn't be heard to its end.
    Piece(Option<String>),
    Done,
    /// The computer is short of memory for the model.
    NoRoom,
    Failed(String),
}

/// Why it gave up.
#[derive(Debug, PartialEq)]
enum Trouble {
    NoRoom,
    Other(String),
}

impl From<String> for Trouble {
    fn from(e: String) -> Self {
        Self::Other(e)
    }
}

fn say(out: &mut impl Write, s: &Say) -> io::Result<()> {
    serde_json::to_writer(&mut *out, s)?;
    out.write_all(b"\n")?;
    out.flush()
}

fn read(input: &mut impl BufRead) -> Result<(Ask, Vec<f32>), String> {
    let mut line = String::new();
    input.read_line(&mut line).map_err(|e| e.to_string())?;
    let ask: Ask = serde_json::from_str(&line).map_err(|e| format!("bad request: {e}"))?;
    if ask.samples > MOST_SAMPLES {
        return Err("the song is too long".into());
    }
    let mut bytes = vec![0; ask.samples * 4];
    input.read_exact(&mut bytes).map_err(|e| format!("the sound stopped short: {e}"))?;
    let pcm = bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
    Ok((ask, pcm))
}

/// The samples of a piece.
fn slice(pcm: &[f32], (a, b): (u32, u32)) -> &[f32] {
    let at = |ms: u32| (ms as usize * RATE / 1000).min(pcm.len());
    &pcm[at(a)..at(b).max(at(a))]
}

/// On the graphics card it's the card or nothing: this model on a
/// processor somebody is using would take minutes a song.
fn load(ask: &Ask) -> Result<Model, String> {
    let backend = if ask.gpu { Backend::Auto } else { Backend::Cpu };
    let model = Model::load_with(&ask.model, &ModelOptions { backend, ..Default::default() }).map_err(|e| e.to_string())?;
    let on = model.device().map_err(|e| e.to_string())?;
    if ask.gpu && matches!(on.device_type, DeviceType::Cpu | DeviceType::Accel) {
        return Err(format!("no graphics card for it, only {}", on.name));
    }
    Ok(model)
}

/// What it needs next to its model's own size.
const ROOM: u64 = 1 << 30;

/// A computer (or container) short of memory is left alone, not brought to
/// a halt. Only Linux says simply what's free; None: not known.
fn free_memory() -> Option<u64> {
    let of = |file: &str| std::fs::read_to_string(file).ok();
    let left = of("/proc/meminfo").and_then(|s| available(&s))?;
    // A container's own limit; "max" without one. Files it read that can be
    // dropped from memory again don't count as used.
    let number = |file: &str| of(file)?.trim().parse::<u64>().ok();
    let limit = number("/sys/fs/cgroup/memory.max").map(|max| {
        let used = number("/sys/fs/cgroup/memory.current").unwrap_or(0);
        let files = of("/sys/fs/cgroup/memory.stat").and_then(|s| droppable(&s)).unwrap_or(0);
        max.saturating_sub(used.saturating_sub(files))
    });
    Some(limit.map_or(left, |l| l.min(left)))
}

fn droppable(stat: &str) -> Option<u64> {
    stat.lines().find_map(|l| l.strip_prefix("inactive_file "))?.trim().parse().ok()
}

fn available(meminfo: &str) -> Option<u64> {
    let kb = meminfo.lines().find_map(|l| l.strip_prefix("MemAvailable:"))?;
    Some(kb.trim().strip_suffix("kB")?.trim().parse::<u64>().ok()? * 1024)
}

fn fits(model: u64, free: Option<u64>) -> bool {
    free.is_none_or(|f| f >= model + ROOM)
}

fn hear(ask: &Ask, pcm: &[f32], out: &mut impl Write) -> Result<(), Trouble> {
    // On a graphics card the model lives in the card's memory.
    if !ask.gpu {
        let size = std::fs::metadata(&ask.model).map_err(|e| format!("its model can't be read: {e}"))?.len();
        if !fits(size, free_memory()) {
            return Err(Trouble::NoRoom);
        }
    }
    let model = load(ask)?;
    let told = |e: io::Error| e.to_string();
    say(out, &Say::On(model.backend())).map_err(told)?;
    let mut session = model.session_with(&SessionOptions { n_threads: ask.threads, ..Default::default() }).map_err(|e| e.to_string())?;
    for p in &ask.pieces {
        let words = match session.run(slice(pcm, *p), &RunOptions::default()) {
            Ok(t) => Some(t.text),
            // Stuck on one phrase, or far too many words: not to be trusted.
            Err(Error::OutputTruncated { .. } | Error::OutputRepetition { .. }) => None,
            Err(e @ (Error::InvalidArgument(_) | Error::InputTooLong(_))) => {
                eprintln!("a piece was skipped: {e}");
                None
            }
            Err(e) => return Err(e.to_string().into()),
        };
        say(out, &Say::Piece(words)).map_err(told)?;
    }
    Ok(())
}

/// Under everything else on the computer (Windows: Platter sets it from outside).
fn step_back(lowest: bool) {
    #[cfg(unix)]
    // SAFETY: changes only this process's own priority.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, if lowest { 19 } else { 10 });
    }
    #[cfg(not(unix))]
    let _ = lowest;
    // When memory runs out after all, this goes first.
    #[cfg(target_os = "linux")]
    let _ = std::fs::write("/proc/self/oom_score_adj", "1000");
}

fn end_with_platter() {
    std::thread::spawn(|| {
        let mut rest = [0; 64];
        while matches!(io::stdin().lock().read(&mut rest), Ok(n) if n > 0) {}
        std::process::exit(0);
    });
}

/// Where the answers go. The libraries under this may print to standard
/// output too: from here on that ends up with the errors.
fn answers() -> Box<dyn Write> {
    #[cfg(unix)]
    // SAFETY: plain descriptor calls on this process's own outputs; the
    // duplicate is owned by the File from here on.
    unsafe {
        use std::os::fd::FromRawFd;
        let fd = libc::dup(1);
        if fd >= 0 && libc::dup2(2, 1) >= 0 {
            return Box::new(std::fs::File::from_raw_fd(fd));
        }
    }
    Box::new(io::stdout())
}

fn main() {
    let mut out = answers();
    let song = read(&mut io::stdin().lock()).map_err(Trouble::from);
    let res = song.and_then(|(ask, pcm)| {
        end_with_platter();
        step_back(ask.lowest);
        hear(&ask, &pcm, &mut out)
    });
    let last = match res {
        Ok(()) => Say::Done,
        Err(Trouble::NoRoom) => Say::NoRoom,
        Err(Trouble::Other(e)) => Say::Failed(e),
    };
    // Platter may be gone already: nobody left to tell.
    let _ = say(&mut out, &last);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(line: &str, samples: &[f32]) -> Result<(Ask, Vec<f32>), String> {
        let mut bytes = format!("{line}\n").into_bytes();
        samples.iter().for_each(|s| bytes.extend(s.to_le_bytes()));
        read(&mut bytes.as_slice())
    }

    #[test]
    fn a_song_is_read_after_its_request() {
        let (a, pcm) = ask(r#"{"model":"m.gguf","threads":2,"gpu":false,"pieces":[[0,1000]],"samples":2}"#, &[0.5, -0.5]).unwrap();
        assert_eq!((a.threads, a.pieces, pcm), (2, vec![(0, 1000)], vec![0.5, -0.5]));
    }

    #[test]
    fn a_song_cut_short_or_far_too_long_is_refused() {
        let line = |n: usize| format!(r#"{{"model":"m","threads":0,"gpu":false,"pieces":[],"samples":{n}}}"#);
        assert!(ask(&line(3), &[0.0]).is_err());
        assert!(ask(&line(usize::MAX), &[0.0]).is_err());
        assert!(ask("hello", &[]).is_err());
    }

    #[test]
    fn a_missing_model_is_said() {
        let (a, pcm) = ask(r#"{"model":"/nowhere/m.gguf","threads":1,"gpu":false,"pieces":[[0,10]],"samples":1}"#, &[0.0]).unwrap();
        let mut out = Vec::new();
        assert!(hear(&a, &pcm, &mut out).is_err());
        assert!(out.is_empty());
    }

    #[test]
    fn it_keeps_off_a_computer_short_of_memory() {
        assert_eq!(available("MemTotal:  16000 kB\nMemFree:  10 kB\nMemAvailable:   2048 kB\n"), Some(2048 * 1024));
        assert_eq!(available("MemTotal:  16000 kB\n"), None);
        assert_eq!(droppable("anon 5\ninactive_file 4096\nactive_file 7\n"), Some(4096));
        assert!(fits(1000, Some(1000 + ROOM)) && fits(1000, None));
        assert!(!fits(1000, Some(999 + ROOM)));
    }

    #[test]
    fn pieces_past_the_end_are_empty() {
        let pcm = vec![0.0; RATE];
        assert_eq!(slice(&pcm, (500, 1500)).len(), RATE / 2);
        assert!(slice(&pcm, (2000, 3000)).is_empty());
    }

    #[test]
    fn answers_are_one_line_each() {
        let mut out = Vec::new();
        for s in [Say::On("CPU".into()), Say::Piece(Some("la\nla".into())), Say::Piece(None), Say::Done] {
            say(&mut out, &s).unwrap();
        }
        assert_eq!(String::from_utf8(out).unwrap(), "{\"on\":\"CPU\"}\n{\"piece\":\"la\\nla\"}\n{\"piece\":null}\n\"done\"\n");
    }
}
