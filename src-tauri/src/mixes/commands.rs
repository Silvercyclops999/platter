//! Tauri commands for mixes (docs/IPC.md "Mixes and radio"). Radio plays
//! through `play_context` with `{ kind: "radio", id: "track:<id>" }` or
//! `"artist:<id>"`; a mix with `{ kind: "mix", id, trackIds? }`.

use tauri::State;

use crate::error::AppResult;

use super::{MixPage, MixService, MixShelves, MixSteer};

/// Home's mix shelves. `tz_offset_min`: the UI's time zone, minutes east of UTC.
#[tauri::command]
pub async fn mixes_home(mixes: State<'_, MixService>, tz_offset_min: Option<i32>) -> AppResult<MixShelves> {
    if let Some(m) = tz_offset_min {
        mixes.set_tz(m);
    }
    mixes.shelves().await
}

/// A mix and its songs; `steer` makes it again leaning one way.
#[tauri::command]
pub async fn mix_page(
    mixes: State<'_, MixService>,
    id: String,
    steer: Option<MixSteer>,
    tz_offset_min: Option<i32>,
) -> AppResult<MixPage> {
    if let Some(m) = tz_offset_min {
        mixes.set_tz(m);
    }
    mixes.page(id, steer).await
}

/// A song or artist radio page (`track:<id>` or `artist:<id>`).
#[tauri::command]
pub async fn radio_page(
    mixes: State<'_, MixService>,
    seed: String,
    steer: Option<MixSteer>,
    salt: Option<u64>,
) -> AppResult<MixPage> {
    mixes.radio_page(seed, steer, salt).await
}

/// Make one mix again with new songs.
#[tauri::command]
pub async fn mix_refresh(mixes: State<'_, MixService>, id: String) -> AppResult<MixPage> {
    mixes.refresh(id).await
}

/// Turn it: the moods the next songs can turn toward from this song.
#[tauri::command]
pub async fn turn_choices(mixes: State<'_, MixService>, track_id: String) -> AppResult<Vec<super::turn::TurnChoice>> {
    mixes.turn_choices(track_id).await
}

/// Turn it: the songs to put up next for a mood. `avoid`: songs already queued.
#[tauri::command]
pub async fn turn_songs(mixes: State<'_, MixService>, track_id: String, mood: String, avoid: Vec<String>) -> AppResult<Vec<String>> {
    mixes.turn_songs(track_id, mood, avoid).await
}

/// "Songs that fit" a playlist: library songs in its style it doesn't have.
/// `shown`: songs already offered, left out so Refresh brings new ones.
#[tauri::command]
pub async fn playlist_fits(
    mixes: State<'_, MixService>,
    id: String,
    shown: Option<Vec<String>>,
    n: Option<usize>,
    salt: Option<u64>,
) -> AppResult<Vec<crate::model::Track>> {
    let salt = salt.unwrap_or_else(|| super::service::now_ms() as u64);
    mixes.playlist_fits(id, shown.unwrap_or_default(), n.unwrap_or(10), salt).await
}
