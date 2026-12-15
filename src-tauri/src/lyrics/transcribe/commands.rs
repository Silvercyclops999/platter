//! Tauri side of transcription (docs/IPC.md "Lyrics transcription"): the
//! commands, the events, and the app's implementations of the service's
//! traits (reading songs, other lyrics sources, pause conditions).

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use async_trait::async_trait;
use tauri::{AppHandle, Emitter, Runtime, State};

use super::audio::{self, AudioError};
use super::model::ModelKind;
use super::{Conditions, OtherLyrics, PauseReason, SongAudio, SongReader, TranscribeEvents, TranscribeStatus, Transcriber, store};
use crate::audio::PlayerHandle;
use crate::audio::cache::cache_key;
use crate::audio::decode::extension_hint;
use crate::db::DbHandle;
use crate::error::{AppError, AppResult};
use crate::lyrics::LyricsService;
use crate::tags::fetch::Reader;

pub const EV_STATUS: &str = "transcribe://status";
pub const EV_DONE: &str = "transcribe://done";

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Done<'a> {
    track_id: &'a str,
    found: bool,
}

impl<R: Runtime> TranscribeEvents for AppHandle<R> {
    fn status(&self, s: &TranscribeStatus) {
        let _ = self.emit(EV_STATUS, s);
    }
    fn done(&self, track_id: &str, found: bool) {
        let _ = self.emit(EV_DONE, Done { track_id, found });
    }
}

/// Songs from the pre-cache, else from the server behind playback (never
/// over the relay).
pub struct AppSongs {
    pub player: PlayerHandle,
    pub audio_dir: PathBuf,
    pub parts: std::sync::Arc<dyn crate::tags::scan::PartSource>,
    pub reader: Reader,
}

#[async_trait]
impl SongReader for AppSongs {
    async fn read(&self, track_id: &str, cancel: &AtomicBool) -> Result<SongAudio, AudioError> {
        self.read_up_to(track_id, cancel, audio::MAX_FILE).await?.ok_or_else(|| AudioError::Unreadable("file too big".into()))
    }

    async fn read_up_to(&self, track_id: &str, cancel: &AtomicBool, max_bytes: u64) -> Result<Option<SongAudio>, AudioError> {
        let track = self
            .player
            .lookup_tracks(&[track_id.to_owned()])
            .await
            .map_err(|e| AudioError::Unreachable(e.to_string()))?
            .into_iter()
            .next()
            .ok_or_else(|| AudioError::Unreadable("not in the library".into()))?;
        let hint = extension_hint(track.codec.as_deref(), track.container.as_deref());
        let cached = self.audio_dir.join(format!("{}.audio", cache_key(&track)));
        if let Some(got) = read_cached(&cached, max_bytes, &hint).await {
            return Ok(got);
        }
        // Playback may be fetching this very song (it's playing or next).
        // Once it's done, a fully streamed song is on disk: look again before
        // reading it a second time over a slow connection.
        if !self.reader.wait_idle(cancel).await {
            return Err(AudioError::Cancelled);
        }
        if let Some(got) = read_cached(&cached, max_bytes, &hint).await {
            return Ok(got);
        }
        let src = self.parts.part(&track.id, &track.part_key).await.map_err(|e| AudioError::Unreachable(e.to_string()))?;
        let bytes = audio::read_whole_up_to(&self.reader, &src, cancel, max_bytes).await?;
        Ok(bytes.map(|bytes| SongAudio { bytes, hint }))
    }
    fn yielding(&self) -> bool {
        // The playing or next song is downloading: reads wait for it.
        self.player.transfer_gate().holder_priority().is_some_and(|p| p <= crate::audio::gate::Priority::Next as u8)
    }
}

/// A song from the pre-cache: None when it isn't there, Some(None) when
/// it's bigger than `max_bytes` (looked up before reading it).
async fn read_cached(path: &std::path::Path, max_bytes: u64, hint: &Option<String>) -> Option<Option<SongAudio>> {
    let meta = tokio::fs::metadata(path).await.ok()?;
    if meta.len() > max_bytes {
        return Some(None);
    }
    let bytes = tokio::fs::read(path).await.ok()?;
    Some((bytes.len() as u64 <= max_bytes).then(|| SongAudio { bytes, hint: hint.clone() }))
}

/// Plex, LRCLIB (when on) and the user's own lyrics.
pub struct AppOther(pub LyricsService);

#[async_trait]
impl OtherLyrics for AppOther {
    async fn has_lyrics(&self, track_id: &str) -> bool {
        self.0.has_other(track_id).await
    }
    async fn official_synced(&self, track_id: &str) -> super::Official {
        self.0.official_synced(track_id).await
    }
}

/// Battery power. A slow connection doesn't pause the batch: its reads
/// already wait until playback has nothing left to download and give way the
/// moment it wants the connection, and songs on disk need no network at all.
pub struct AppConditions;

#[async_trait]
impl Conditions for AppConditions {
    async fn pause_reason(&self) -> Option<PauseReason> {
        let battery = tokio::task::spawn_blocking(crate::platform::power::on_battery).await.unwrap_or(false);
        battery.then_some(PauseReason::Battery)
    }
}

#[tauri::command]
pub async fn transcribe_status(t: State<'_, Transcriber>) -> AppResult<TranscribeStatus> {
    Ok(t.status())
}

#[tauri::command]
pub async fn transcribe_model_download(t: State<'_, Transcriber>, model: ModelKind) -> AppResult<()> {
    t.download_model(model)
}

#[tauri::command]
pub async fn transcribe_model_cancel(t: State<'_, Transcriber>) -> AppResult<()> {
    t.cancel_download();
    Ok(())
}

#[tauri::command]
pub async fn transcribe_model_delete(t: State<'_, Transcriber>, model: ModelKind) -> AppResult<()> {
    t.delete_model(model)
}

#[tauri::command]
pub async fn transcribe_track(t: State<'_, Transcriber>, track_id: String) -> AppResult<()> {
    if !crate::lyrics::user::valid_track_id(&track_id) {
        return Err(AppError::Invalid("track id".into()));
    }
    t.settle_gpu().await;
    t.transcribe_track(&track_id)
}

#[tauri::command]
pub async fn transcribe_album(t: State<'_, Transcriber>, album_id: String) -> AppResult<usize> {
    t.transcribe_album(&album_id).await
}

#[tauri::command]
pub async fn transcribe_unreleased(t: State<'_, Transcriber>) -> AppResult<usize> {
    t.transcribe_unreleased().await
}

#[tauri::command]
pub async fn transcribe_pause(t: State<'_, Transcriber>, paused: bool) -> AppResult<()> {
    if paused {
        t.pause()
    } else {
        t.resume()
    }
    Ok(())
}

/// Songs done with another model while the chosen one downloaded, again with it.
#[tauri::command]
pub async fn transcribe_redo(t: State<'_, Transcriber>) -> AppResult<usize> {
    t.redo_other_model()
}

#[tauri::command]
pub async fn transcribe_cancel(t: State<'_, Transcriber>, track_id: Option<String>) -> AppResult<()> {
    t.cancel(track_id.as_deref());
    Ok(())
}

/// True when the song was transcribed and no words were found.
#[tauri::command]
pub async fn transcribe_found_nothing(db: State<'_, DbHandle>, track_id: String) -> AppResult<bool> {
    db.read_async(move |c| store::found_nothing(c, &track_id)).await
}

/// Each song that starts, and the next ones in the queue, go to
/// [`Transcriber::follow`], so songs without lyrics are written down as
/// they play.
pub fn follow_playback(t: Transcriber, player: PlayerHandle, mut events: tokio::sync::broadcast::Receiver<crate::audio::TrackingEvent>) {
    use tokio::sync::broadcast::error::RecvError;
    tauri::async_runtime::spawn(async move {
        loop {
            let playing = match events.recv().await {
                Ok(crate::audio::TrackingEvent::TrackStarted { track, .. }) => track.id,
                Ok(_) | Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return,
            };
            let next = match player.state().await {
                Ok(s) => s.queue.user_queue.iter().chain(&s.queue.next_up).map(|i| i.track.id.clone()).take(super::FOLLOW_AHEAD).collect(),
                Err(_) => Vec::new(),
            };
            t.follow(Some(playing), next).await;
        }
    });
}

/// This computer writes lyrics down for the user's other devices when they
/// ask, while it hears the voice apart (a graphics card): the playing song
/// at once, the next ones after it.
pub struct ServeLyrics(pub Transcriber);

impl crate::sync::devices::protocol::LyricsServe for ServeLyrics {
    fn offers(&self) -> bool {
        self.0.hears_voice()
    }

    fn want(&self, ids: Vec<String>) {
        let t = self.0.clone();
        tauri::async_runtime::spawn(async move {
            let mut ids = ids.into_iter();
            let playing = ids.next();
            t.follow_asked(playing, ids.collect()).await;
        });
    }
}

/// A computer asked for lyrics gets this long before the Bridge is asked
/// for the songs still without words (it went off, or its words are slow).
pub const COMPUTER_GRACE: std::time::Duration = std::time::Duration::from_secs(45);

/// Where songs can't be written down on this device (the phone, or a
/// computer with transcription off), each song that starts asks for it and
/// the next ones to be written down at home: a computer of the user's that
/// does it and is on first, otherwise the Bridge (see `Desktop::want_lyrics`).
/// `asked` hears the songs asked, for "Writing down the words".
pub fn ask_home_for_playback(
    t: Transcriber,
    bridge: std::sync::Arc<crate::homeside::desktop::Desktop>,
    computer: crate::homeside::desktop::ComputerAsk,
    player: PlayerHandle,
    mut events: tokio::sync::broadcast::Receiver<crate::audio::TrackingEvent>,
    asked: std::sync::Arc<dyn Fn(Vec<String>) + Send + Sync>,
) {
    use tokio::sync::broadcast::error::RecvError;
    tauri::async_runtime::spawn(async move {
        loop {
            let playing = match events.recv().await {
                Ok(crate::audio::TrackingEvent::TrackStarted { track, .. }) => track.id,
                Ok(_) | Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return,
            };
            if t.writes_here() {
                continue;
            }
            let next = match player.state().await {
                Ok(s) => s.queue.user_queue.iter().chain(&s.queue.next_up).map(|i| i.track.id.clone()).take(super::ASKED_AHEAD).collect(),
                Err(_) => Vec::new(),
            };
            let w = bridge.want_lyrics(playing.clone(), next, Some(&computer)).await;
            if w.ids.is_empty() {
                continue;
            }
            asked(w.ids.clone());
            if w.by_computer {
                let (bridge, player, asked) = (bridge.clone(), player.clone(), asked.clone());
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(COMPUTER_GRACE).await;
                    let still = match player.state().await {
                        Ok(s) => s.queue.current.as_ref().is_some_and(|c| c.track.id == playing),
                        Err(_) => false,
                    };
                    let ids: Vec<String> = w.ids.into_iter().filter(|id| still || *id != playing).collect();
                    let again = bridge.lyrics_still_wanted(ids).await;
                    if !again.is_empty() {
                        asked(again);
                    }
                });
            }
        }
    });
}
