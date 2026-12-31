//! Library import commands. Nothing here writes to Plex: saving an imported
//! playlist or liking its songs there uses the usual playlist and like
//! commands, from an explicit click.

use std::path::PathBuf;

use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

use super::server::device::AtServer;
use super::store::{self, Decision, ImportedList, ImportedListPage, MissingSong, ReviewItem, SourceReport};
use super::{Skipped, files, played, sources};
use crate::db::DbHandle;
use crate::error::{AppError, AppResult};
use crate::settings::SettingsState;

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Everything the import screens show.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportOverview {
    pub reports: Vec<SourceReport>,
    pub lists: Vec<ImportedList>,
    pub review_count: u64,
    pub missing_count: u64,
}

#[tauri::command]
pub async fn import_overview(db: State<'_, DbHandle>) -> AppResult<ImportOverview> {
    // History imported before plays were folded counts its songs once folded.
    let unfolded = db
        .read_async(|c| Ok(c.query_row("SELECT EXISTS (SELECT 1 FROM imported_plays WHERE title_fold IS NULL)", [], |r| r.get::<_, bool>(0))?))
        .await?;
    if unfolded {
        db.write_async(played::fill_folds).await?;
    }
    db.read_async(|c| {
        let (review_count, songs_missing) = store::queue_counts(c)?;
        let missing_count = songs_missing + store::wanted_albums(c)?.len() as u64;
        Ok(ImportOverview { reports: store::reports(c)?, lists: store::lists(c)?, review_count, missing_count })
    })
    .await
}

/// Opens a file or folder picker for an import. None when cancelled.
#[tauri::command]
pub async fn import_choose(app: AppHandle, folder: bool) -> AppResult<Option<String>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let d = app.dialog().file().set_title(if folder { "Choose the folder to import" } else { "Choose the file to import" });
    if folder {
        crate::platform::pick_folder(d, move |p| {
            let _ = tx.send(p);
        });
    } else {
        d.add_filter("Import files", &["zip", "json", "csv", "tsv", "txt", "m3u", "m3u8", "xml"]).pick_file(move |p| {
            let _ = tx.send(p);
        });
    }
    let Some(picked) = rx.await.ok().flatten() else { return Ok(None) };
    let path = picked.into_path().map_err(|e| AppError::Io(format!("pick: {e}")))?;
    Ok(Some(path.to_string_lossy().into_owned()))
}

/// Imports what's at `path` for a source the user turned on, and returns
/// that source's report.
#[tauri::command]
pub async fn import_run(db: State<'_, DbHandle>, settings: State<'_, SettingsState>, source: String, path: String) -> AppResult<SourceReport> {
    let src = sources::source(&source).ok_or_else(|| AppError::Invalid(format!("unknown import source {source}")))?;
    if !settings.get().await?.import_sources.iter().any(|s| s == &source) {
        return Err(AppError::Invalid("Turn this source on in Settings first.".into()));
    }
    let db = db.inner().clone();
    tokio::task::spawn_blocking(move || run(&db, src, &PathBuf::from(path), now_ms()))
        .await
        .map_err(|e| AppError::Internal(format!("import task: {e}")))?
}

/// What to say when files had nothing to import, with what was left out.
pub fn nothing_usable(s: &Skipped) -> String {
    let plural = |n: u64, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut parts = Vec::new();
    if s.podcasts > 0 {
        parts.push(plural(s.podcasts, "podcast or audiobook record", "podcast or audiobook records"));
    }
    if s.short_plays > 0 {
        parts.push(plural(s.short_plays, "play under 30 seconds", "plays under 30 seconds"));
    }
    if s.private_plays > 0 {
        parts.push(plural(s.private_plays, "private play", "private plays"));
    }
    if s.no_metadata > 0 {
        parts.push(plural(s.no_metadata, "record with no song name", "records with no song name"));
    }
    if s.incomplete_rows > 0 {
        parts.push(plural(s.incomplete_rows, "row without an artist or title", "rows without an artist or title"));
    }
    if parts.is_empty() {
        "Those files had no songs, playlists or plays in them.".into()
    } else {
        format!("Those files had no songs Platter could use. Left out: {}.", parts.join(", "))
    }
}

/// Reads, matches and stores one import (blocking).
pub fn run(db: &DbHandle, src: &sources::Source, path: &std::path::Path, now: i64) -> AppResult<SourceReport> {
    let input = files::read_input(path)?;
    if input.is_empty() {
        return Err(AppError::Invalid("Nothing Platter can import was found there.".into()));
    }
    let parsed = src.parser.parse(&input)?;
    // The files' bytes aren't needed while matching and writing.
    drop(input);
    if parsed.is_empty() {
        return Err(AppError::Invalid(nothing_usable(&parsed.skipped)));
    }
    let ranks = db.source_ranks();
    let id = src.id;
    let prepared = db.read(|c| store::prepare(c, id, parsed, ranks))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
    db.write(|c| store::write(c, id, name.as_deref(), prepared, id == "streaming", now))?;
    let ranks = db.source_ranks();
    db.write(|c| {
        played::keep_up(c, ranks, now);
        Ok(())
    })?;
    db.read(store::reports)?
        .into_iter()
        .find(|r| r.source == id)
        .ok_or_else(|| AppError::Internal("import report missing".into()))
}

#[tauri::command]
pub async fn import_review_queue(db: State<'_, DbHandle>) -> AppResult<Vec<ReviewItem>> {
    db.read_async(store::review_queue).await
}

#[tauri::command]
pub async fn import_review(db: State<'_, DbHandle>, song_id: i64, decision: Decision) -> AppResult<()> {
    db.write_async(move |c| store::review(c, song_id, &decision, now_ms())).await
}

#[tauri::command]
pub async fn import_list_page(db: State<'_, DbHandle>, id: String) -> AppResult<ImportedListPage> {
    db.read_async(move |c| store::list_page(c, &id)).await
}

#[tauri::command]
pub async fn import_missing(db: State<'_, DbHandle>) -> AppResult<Vec<MissingSong>> {
    db.read_async(|c| store::missing(c, store::MISSING_MAX)).await
}

/// Albums added to the Missing list by hand, newest first.
#[tauri::command]
pub async fn import_missing_albums(db: State<'_, DbHandle>) -> AppResult<Vec<store::MissingAlbum>> {
    db.read_async(store::missing_albums).await
}

/// Remember an album that isn't in the library on the Missing list.
#[tauri::command]
pub async fn import_missing_album_add(db: State<'_, DbHandle>, album: store::WantedAlbum) -> AppResult<Vec<store::WantedAlbum>> {
    let now = now_ms() / 1000;
    db.write_async(move |c| store::add_wanted(c, album, now)).await
}

#[tauri::command]
pub async fn import_missing_album_remove(db: State<'_, DbHandle>, release_group_id: String) -> AppResult<Vec<store::WantedAlbum>> {
    db.write_async(move |c| store::remove_wanted(c, &release_group_id)).await
}

/// Opens a store search page from the Missing list.
#[tauri::command]
pub async fn import_open_link(app: AppHandle, url: String) -> AppResult<()> {
    if !store::link_allowed(&url) {
        return Err(AppError::Invalid("link not allowed".into()));
    }
    app.opener().open_url(url, None::<&str>).map_err(|e| AppError::Internal(format!("open browser: {e}")))
}

/// Forgets everything imported from a source.
#[tauri::command]
pub async fn import_forget(db: State<'_, DbHandle>, source: String) -> AppResult<()> {
    db.write_async(move |c| store::forget(c, &source)).await
}

/// Takes a song out of one imported list.
#[tauri::command]
pub async fn import_list_remove(db: State<'_, DbHandle>, list_id: String, song_id: i64) -> AppResult<()> {
    db.write_async(move |c| store::remove_from_list(c, &list_id, song_id)).await
}

// ------------------------------------------------------------------ played a lot

fn sync_store(app: &AppHandle) -> Option<crate::sync::SyncStore> {
    use tauri::Manager;
    app.try_state::<crate::sync::commands::SyncService>().map(|s| s.store.clone())
}

/// The hidden rows of "Played a lot" (synced), by key.
async fn hidden(app: &AppHandle) -> Vec<(String, played::HiddenRow)> {
    let Some(s) = sync_store(app) else { return Vec::new() };
    let all = s.run(|s| s.list(&crate::sync::store::PLAYED_HIDDEN)).await.unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
    all.into_iter().map(|(k, h)| (played::key_now(&k), h)).filter(|(k, _)| seen.insert(k.clone())).collect()
}

/// Takes a row off, under the key it had before too.
fn unhide(s: &crate::sync::SyncStore, key: &str) -> AppResult<()> {
    for k in std::iter::once(key.to_string()).chain(played::keys_before(key)) {
        s.remove(&crate::sync::store::PLAYED_HIDDEN, &k)?;
    }
    Ok(())
}

/// A page of "Played a lot, not in your library": imported history plays
/// with no library match, by song or by album, most played first.
#[tauri::command]
pub async fn import_played(app: AppHandle, db: State<'_, DbHandle>, settings: State<'_, SettingsState>, query: played::Query) -> AppResult<played::PlayedPage> {
    let ranks = db.source_ranks();
    let now = now_ms();
    db.write_async(move |c| {
        played::keep_up(c, ranks, now);
        Ok(())
    })
    .await?;
    let keys: Vec<String> = hidden(&app).await.into_iter().map(|(k, _)| k).collect();
    let skip_sleep = settings.get().await?.played_skip_sleep;
    db.read_async(move |c| played::list(c, &query, &played::with_sleep(c, keys, skip_sleep), now)).await
}

/// Artists left out as sleep and background music (played almost only late
/// at night), most played first. Empty with the `playedSkipSleep` setting off.
#[tauri::command]
pub async fn import_played_sleep(app: AppHandle, db: State<'_, DbHandle>, settings: State<'_, SettingsState>) -> AppResult<Vec<played::SleepArtist>> {
    if !settings.get().await?.played_skip_sleep {
        return Ok(Vec::new());
    }
    let keys: Vec<String> = hidden(&app).await.into_iter().map(|(k, _)| k).collect();
    db.read_async(move |c| played::sleep_cached(c, &keys)).await
}

/// Keep an artist that was left out as sleep music (`keep` true), or let
/// the sleep check leave it out again (synced).
#[tauri::command]
pub async fn import_played_keep(app: AppHandle, artist: String, keep: bool) -> AppResult<()> {
    let key = played::keep_key(&artist)?;
    let s = sync_store(&app).ok_or_else(|| AppError::Internal("the sync store isn't ready".into()))?;
    let row = played::HiddenRow {
        kind: played::KEEP_KIND.into(),
        artist: artist.chars().take(200).collect(),
        name: String::new(),
        hidden_at: now_ms() / 1000,
    };
    s.run(move |s| {
        if keep {
            s.put(&crate::sync::store::PLAYED_HIDDEN, &key, &row)
        } else {
            unhide(s, &key)
        }
    })
    .await
}

/// Hide a song, an album or a whole artist from "Played a lot" (synced),
/// or bring it back with `hide` false. Returns what's hidden.
#[tauri::command]
pub async fn import_played_hide(app: AppHandle, kind: String, artist: String, name: Option<String>, hide: bool) -> AppResult<Vec<played::HiddenRow>> {
    let name = name.unwrap_or_default();
    let key = played::hide_key_for(&kind, &artist, &name)?;
    let s = sync_store(&app).ok_or_else(|| AppError::Internal("the sync store isn't ready".into()))?;
    let row = played::HiddenRow {
        kind: kind.clone(),
        artist: artist.chars().take(200).collect(),
        name: if kind == "artist" { String::new() } else { name.chars().take(200).collect() },
        hidden_at: now_ms() / 1000,
    };
    s.run(move |s| {
        if hide {
            s.put(&crate::sync::store::PLAYED_HIDDEN, &key, &row)
        } else {
            unhide(s, &key)
        }
    })
    .await?;
    import_played_hidden(app).await
}

/// What's hidden from "Played a lot", newest first.
#[tauri::command]
pub async fn import_played_hidden(app: AppHandle) -> AppResult<Vec<played::HiddenRow>> {
    let mut all: Vec<played::HiddenRow> = hidden(&app).await.into_iter().map(|(_, h)| h).filter(|h| h.kind != played::KEEP_KIND).collect();
    all.sort_by_key(|h| std::cmp::Reverse(h.hidden_at));
    Ok(all)
}

// ------------------------------------------------------------------ bring music over

/// The bring-over page: what came over, the albums to get and how it's going.
#[tauri::command]
pub async fn bring_status(at: State<'_, AtServer>) -> AppResult<Value> {
    at.bring_status().await
}

/// Step 1: read a dropped or picked file, whatever it is, and send what's found.
#[tauri::command]
pub async fn bring_read(bring: State<'_, super::bring::Bring>, at: State<'_, AtServer>, path: String) -> AppResult<Value> {
    bring.read(PathBuf::from(path)).await?;
    at.bring_status().await
}

/// Bring over a source imported another way (the connected account).
#[tauri::command]
pub async fn bring_adopt(at: State<'_, AtServer>, source: String) -> AppResult<Value> {
    at.adopt(&source).await
}

/// Step 3: get the albums not asked for yet: the ones that go first, with
/// `singles` the ones wanted for one song, or those named.
#[tauri::command]
pub async fn bring_get(at: State<'_, AtServer>, keys: Option<Vec<String>>, singles: Option<bool>) -> AppResult<Value> {
    use super::bring::Ask;
    at.get(match keys {
        Some(k) => Ask::These(k),
        None if singles.unwrap_or(false) => Ask::Singles,
        None => Ask::Main,
    })
    .await
}

/// Songs that left one of the account's lists, waiting for a yes or a no.
#[tauri::command]
pub async fn bring_leaving(at: State<'_, AtServer>, target: String, remove: bool) -> AppResult<Value> {
    at.settle(target, remove).await
}

/// Where Lidarr probably is, for the inline setup.
#[tauri::command]
pub async fn bring_lidarr_guesses(plex: State<'_, crate::plex::PlexState>) -> AppResult<Vec<String>> {
    let url = match plex.client().await {
        Ok(c) => Some(c.base_url().to_string()),
        Err(_) => None,
    };
    Ok(super::bring::lidarr_guesses(url.as_deref()))
}

/// A brought-over playlist's songs that aren't in the library yet.
#[tauri::command]
pub async fn bring_waiting_rows(at: State<'_, AtServer>, playlist_id: String) -> AppResult<Value> {
    at.waiting(playlist_id).await
}

/// Step 1 with a file dropped on the page: the body is the file, the
/// `x-file-name` header (percent-encoded) its name. It's read from a
/// private temporary copy, removed afterwards.
#[tauri::command]
pub async fn bring_read_dropped(bring: State<'_, super::bring::Bring>, at: State<'_, AtServer>, request: tauri::ipc::Request<'_>) -> AppResult<Value> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else {
        return Err(AppError::Invalid("The file didn't arrive. Try Choose file instead.".into()));
    };
    if bytes.len() as u64 > files::MAX_FILE_BYTES {
        return Err(AppError::Invalid("That file is too big to drop. Unzip it and pick the folder instead.".into()));
    }
    let name = request
        .headers()
        .get("x-file-name")
        .and_then(|v| v.to_str().ok())
        .map(|v| percent_encoding::percent_decode_str(v).decode_utf8_lossy().into_owned())
        .unwrap_or_default();
    let dir = std::env::temp_dir().join(format!("platter-bring-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).map_err(|e| AppError::Io(format!("temp folder: {e}")))?;
    let path = dir.join(super::bring::safe_file_name(&name));
    let out = match std::fs::write(&path, bytes) {
        Ok(()) => bring.read(path).await,
        Err(e) => Err(AppError::Io(format!("write dropped file: {e}"))),
    };
    let _ = std::fs::remove_dir_all(&dir);
    out?;
    at.bring_status().await
}
