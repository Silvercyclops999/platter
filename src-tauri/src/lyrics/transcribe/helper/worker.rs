//! The helper process's side: started as `platter --speech-worker` before
//! anything else in the app (no window, no tray, no single-instance lock).
//! It reads requests from stdin, runs the speech model and writes progress
//! and the result to stdout. It ends when stdin closes (the app stopped it,
//! or the app itself is gone).

use std::io::{self, Read, Write};
use std::sync::Arc;
use std::sync::mpsc;

use parking_lot::Mutex;

use super::super::engine::{self, RecognizeError, Recognizer, Step, Stop};
use super::super::voice::{self, Separator, VoiceError};
use super::proto::{self, Reply, Request};

enum Work {
    Run { req: Request, pcm: Vec<f32>, stop: Stop },
    Unload,
}

type Out = Arc<Mutex<Box<dyn Write + Send>>>;

fn send(out: &Out, reply: &Reply) -> io::Result<()> {
    proto::write_msg(&mut *out.lock(), reply)
}

/// Serves requests until `input` ends. Runs happen one at a time on this
/// thread (the speech library's own threads are the run's thread budget,
/// this one included); requests are read on one more thread, which only
/// waits on the pipe, so a cancel arrives mid-run.
/// `lower` is called before each run with whether to go lowest. `sep`
/// separates the voice when this build can.
pub fn serve(
    mut input: Box<dyn Read + Send>,
    output: Box<dyn Write + Send>,
    rec: Arc<dyn Recognizer>,
    sep: Option<Arc<dyn Separator>>,
    lower: &dyn Fn(bool),
) -> io::Result<()> {
    let out: Out = Arc::new(Mutex::new(output));
    send(&out, &Reply::Hello { version: proto::VERSION })?;
    // Each run gets its own, so a cancel meant for one never reaches the next.
    let current: Arc<Mutex<Stop>> = Arc::new(Mutex::new(Stop::new()));
    let (tx, rx) = mpsc::channel::<Work>();
    let reader = {
        let current = current.clone();
        std::thread::spawn(move || {
            loop {
                let req = match proto::read_msg::<_, Request>(&mut input) {
                    Ok(Some(r)) => r,
                    Ok(None) => break,
                    Err(e) => {
                        tracing::warn!("speech helper: bad request: {e}");
                        break;
                    }
                };
                let work = match req {
                    Request::Cancel => {
                        current.lock().give_way();
                        continue;
                    }
                    Request::Unload => Work::Unload,
                    Request::Transcribe { samples, .. } | Request::Separate { frames: samples, .. } => {
                        let samples = if matches!(req, Request::Separate { .. }) { samples * 2 } else { samples };
                        let pcm = match proto::read_samples(&mut input, samples) {
                            Ok(p) => p,
                            Err(e) => {
                                tracing::warn!("speech helper: bad samples: {e}");
                                break;
                            }
                        };
                        // A cancel read from here on is this run's (the app
                        // sends a request only after the last one's reply).
                        let stop = Stop::new();
                        *current.lock() = stop.clone();
                        Work::Run { req, pcm, stop }
                    }
                };
                if tx.send(work).is_err() {
                    break;
                }
            }
            // The app is gone or stopped us: stop whatever runs.
            current.lock().give_way();
        })
    };
    let mut result = Ok(());
    for work in rx {
        let progress: engine::Progress = {
            let out = out.clone();
            let last = Arc::new(Mutex::new(None::<Step>));
            Arc::new(move |step| {
                let mut l = last.lock();
                if *l != Some(step) {
                    *l = Some(step);
                    let _ = send(&out, &Reply::Progress { step });
                }
            })
        };
        let sent = match work {
            Work::Unload => {
                rec.unload();
                if let Some(s) = &sep {
                    s.unload();
                }
                continue;
            }
            Work::Run { req: Request::Transcribe { model, kind, threads, language, prompt, plain_times, beam, pieces, words_only, lowest, .. }, pcm, stop } => {
                lower(lowest);
                let hints = engine::Hints { language, prompt, plain_times, beam, pieces, words_only };
                let reply = match rec.transcribe(&model, kind, &pcm, threads, &hints, stop, progress) {
                    Ok(segments) => Reply::Done { segments },
                    Err(RecognizeError::Cancelled) => Reply::Cancelled,
                    Err(RecognizeError::Failed(message)) => Reply::Failed { message },
                    Err(RecognizeError::Crashed) => Reply::Failed { message: "crashed".into() },
                };
                send(&out, &reply)
            }
            Work::Run { req: Request::Separate { weights, threads, lowest, .. }, pcm, stop } => {
                lower(lowest);
                let res = match &sep {
                    Some(s) => s.vocals(&weights, &pcm, threads, stop, progress),
                    None => Err(VoiceError::Failed("this build doesn't separate voices".into())),
                };
                drop(pcm);
                let sent = match res {
                    Ok(v) => send(&out, &Reply::Vocals { samples: v.len() }).and_then(|_| proto::write_samples(&mut *out.lock(), &v)),
                    Err(VoiceError::Cancelled) => send(&out, &Reply::Cancelled),
                    Err(VoiceError::Failed(message)) => send(&out, &Reply::Failed { message }),
                    Err(VoiceError::Crashed) => send(&out, &Reply::Failed { message: "crashed".into() }),
                };
                give_back();
                sent
            }
            Work::Run { .. } => continue,
        };
        if let Err(e) = sent {
            result = Err(e);
            break;
        }
    }
    drop(reader);
    result
}

/// Separating a song leaves about a gigabyte free in this process, which the
/// C library on Linux keeps: hand it to other programs.
fn give_back() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: takes no pointers and may be called at any time.
    unsafe {
        libc::malloc_trim(0);
    }
}

/// The helper process's whole life. Returns the exit code.
pub fn main() -> i32 {
    let _ = tracing_subscriber::fmt().with_writer(io::stderr).with_ansi(false).with_target(false).try_init();
    // Before the speech library starts: whether it may use the graphics card.
    super::super::gpu::allow_from_env();
    let output = protocol_stdout();
    match serve(Box::new(io::stdin()), output, engine::in_process(), voice::in_process(), &crate::platform::cpu::lower_this_process) {
        Ok(()) => 0,
        Err(e) => {
            tracing::warn!("speech helper stopped: {e}");
            1
        }
    }
}

/// Stdout for the protocol only: on macOS and Linux anything else the
/// speech library prints to stdout goes to stderr instead. (On Windows it
/// logs to stderr already; a stray line would show up as a bad frame.)
fn protocol_stdout() -> Box<dyn Write + Send> {
    #[cfg(unix)]
    {
        use std::os::fd::FromRawFd;
        unsafe extern "C" {
            fn dup(fd: i32) -> i32;
            fn dup2(from: i32, to: i32) -> i32;
        }
        // SAFETY: plain descriptor calls on this process's own stdout and
        // stderr; the duplicate is owned by the File from here on.
        unsafe {
            let fd = dup(1);
            if fd >= 0 && dup2(2, 1) >= 0 {
                return Box::new(std::fs::File::from_raw_fd(fd));
            }
        }
    }
    Box::new(io::stdout())
}
