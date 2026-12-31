//! iPhone glue for songs kept on the Apple Watch (see `apple_watch_keep.rs`).
//!
//! The plan is made again a moment after anything it reads changes, then
//! the manifest and the songs the watch lacks go out through
//! `PlatterWatchLink` (WatchConnectivity file transfers, which carry on in
//! the background). Plays and likes from the watch come back here.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::OnceLock;
use std::time::Duration;

use base64::Engine as _;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::AnyClass;
use objc2_foundation::NSString;
use parking_lot::Mutex;
use tauri::{AppHandle, Listener, Manager, Wry};

use super::apple_watch::{self as w, WatchPlay};
use super::apple_watch_keep::{self as keep, Kept, Manifest, SongFile, SongMeta};
use crate::db::{ArtCache, DbHandle, listens};
use crate::downloads::{Downloads, ItemKind, store};
use crate::likes::Likes;

/// Plans wait this long after a change, so a burst makes one plan.
const SETTLE: Duration = Duration::from_secs(2);
/// The device plays on the watch are logged with.
pub const WATCH_DEVICE: &str = "Apple Watch";
/// Covers kept in memory between plans.
const COVERS_MAX: usize = 400;

#[derive(Default)]
struct Sync {
    rev: u64,
    /// The songs the watch said it holds.
    have: HashSet<String>,
    manifest: Option<Manifest>,
    files: BTreeMap<String, SongFile>,
    /// Small covers made so far, base64, by cover key.
    covers: HashMap<String, String>,
}

static SYNC: Mutex<Option<Sync>> = Mutex::new(None);
static KICK: OnceLock<tokio::sync::mpsc::UnboundedSender<()>> = OnceLock::new();
static APP: OnceLock<AppHandle<Wry>> = OnceLock::new();
/// What the watch holds, kept across launches so a restart doesn't send
/// everything again (kv, JSON list of song ids).
const KEY_HAVE: &str = "watch.have";
/// A failed transfer is tried again after this, so a full watch isn't
/// asked over and over.
const RETRY_AFTER: Duration = Duration::from_secs(60);

fn with_sync<T>(f: impl FnOnce(&mut Sync) -> T) -> T {
    let mut g = SYNC.lock();
    f(g.get_or_insert_with(Sync::default))
}

fn link() -> Option<&'static AnyClass> {
    AnyClass::get(c"PlatterWatchLink")
}

/// Asks for a new plan.
pub fn kick() {
    if let Some(tx) = KICK.get() {
        let _ = tx.send(());
    }
}

/// The app is set up: plan when anything the plan reads changes.
pub fn attach(app: &AppHandle<Wry>) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    if KICK.set(tx).is_err() {
        return;
    }
    let _ = APP.set(app.clone());
    let have: Vec<String> = app
        .state::<DbHandle>()
        .read(|c| crate::db::store::kv_get(c, KEY_HAVE))
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    with_sync(|s| s.have.extend(have));
    for event in [crate::downloads::commands::EV_CHANGED, "settings://changed", "library://changed", "likes://changed"] {
        app.listen_any(event, |_| kick());
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        while rx.recv().await.is_some() {
            tokio::time::sleep(SETTLE).await;
            while rx.try_recv().is_ok() {}
            if let Err(e) = run(&app).await {
                tracing::warn!("watch songs: {e}");
            }
        }
    });
    kick();
}

/// Makes the plan, sends the manifest when it changed, then the songs the
/// watch lacks.
async fn run(app: &AppHandle<Wry>) -> Result<(), String> {
    if !super::apple_watch_ios::watch_here() {
        return Ok(());
    }
    let db = app.state::<DbHandle>().inner().clone();
    let dir = app.state::<Downloads>().inner().dir();
    let settings = crate::settings::load(&db);
    let room = keep::room_bytes(settings.phone_watch_room_gb);
    let liked_min = settings.liked_min_rating();
    // Plans count up across launches too: the watch takes only a newer one.
    let now_s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let rev = with_sync(|s| (s.rev + 1).max(now_s));
    let (mut manifest, files) = db
        .read_async(move |c| {
            let kept = keep::load(c)?;
            // Read first: a read that fails must not empty an item, or the
            // watch would delete its songs.
            let mut tracks: HashMap<(ItemKind, String), Vec<String>> = HashMap::new();
            for k in &kept {
                tracks.insert((k.kind, k.id.clone()), store::item_tracks(c, &k.key())?);
            }
            let songs_of = |k: &Kept| tracks.get(&(k.kind, k.id.clone())).cloned().unwrap_or_default();
            let file_of = |id: &str| {
                let row = store::file(c, id).ok()??;
                if row.state != "done" {
                    return None;
                }
                Some(SongFile { path: dir.join(row.file?), size: row.size })
            };
            let mut ids: Vec<String> = Vec::new();
            for k in &kept {
                ids.extend(songs_of(k));
            }
            ids.sort();
            ids.dedup();
            let metas: HashMap<String, SongMeta> = crate::db::queries::tracks_by_ids(c, &ids)?
                .into_iter()
                .map(|t| {
                    let artist = t.track_artist.clone().filter(|a| !a.trim().is_empty()).unwrap_or_else(|| t.artist_title.clone());
                    let liked = t.user_rating.is_some_and(|r| f64::from(r) >= liked_min);
                    (t.id.clone(), SongMeta { title: t.title, artist, album: t.album_title, duration_ms: t.duration_ms, cover_key: t.thumb, liked })
                })
                .collect();
            Ok(keep::plan(rev, &kept, songs_of, file_of, |id| metas.get(id).cloned(), |_| None, room))
        })
        .await
        .map_err(|e| e.to_string())?;
    let changed = with_sync(|s| {
        let same = s.manifest.as_ref().is_some_and(|m| m.items == manifest.items && m.songs == manifest.songs);
        if !same {
            s.rev = rev;
            // The watch deletes what the new plan leaves out.
            let wanted = manifest.song_ids();
            s.have.retain(|id| wanted.contains(id.as_str()));
        }
        s.files = files;
        !same
    });
    if changed {
        save_have();
        manifest.covers = covers(app, &manifest).await;
        send_manifest(app, &manifest)?;
        with_sync(|s| s.manifest = Some(manifest));
    }
    send_songs();
    Ok(())
}

/// Small covers for the manifest, made once and kept.
async fn covers(app: &AppHandle<Wry>, m: &Manifest) -> BTreeMap<String, String> {
    let art = app.state::<ArtCache>().inner().clone();
    let mut out = BTreeMap::new();
    for key in m.cover_keys().into_iter().take(COVERS_MAX) {
        if let Some(b) = with_sync(|s| s.covers.get(&key).cloned()) {
            out.insert(key, b);
            continue;
        }
        let Ok(img) = art.get_or_fetch(&key, w::COVER_SIDE, w::COVER_SIDE).await else { continue };
        let Ok(Ok(small)) = tauri::async_runtime::spawn_blocking(move || w::watch_cover(&img.bytes)).await else { continue };
        let b = base64::engine::general_purpose::STANDARD.encode(small);
        with_sync(|s| {
            if s.covers.len() < COVERS_MAX {
                s.covers.insert(key.clone(), b.clone());
            }
        });
        out.insert(key, b);
    }
    out
}

fn send_manifest(app: &AppHandle<Wry>, m: &Manifest) -> Result<(), String> {
    let dir = app.path().app_cache_dir().map_err(|e| e.to_string())?.join("watch");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("manifest-{}.json", m.rev));
    std::fs::write(&path, serde_json::to_vec(m).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    // Older manifests are no longer needed once a newer one goes out (a
    // transfer still running keeps its own copy).
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            if e.path() != path {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let Some(class) = link() else { return Ok(()) };
    let p = NSString::from_str(&path.to_string_lossy());
    // SAFETY: our Swift class's class method taking a path and a revision.
    unsafe {
        let _: () = msg_send![class, sendManifest: &*p, rev: m.rev as i64];
    }
    Ok(())
}

/// The songs on their way to the watch now.
fn sending() -> HashSet<String> {
    let Some(class) = link() else { return HashSet::new() };
    // SAFETY: our Swift class's class property returning an NSString.
    let s: Option<Retained<NSString>> = unsafe { msg_send![class, sendingSongs] };
    s.and_then(|s| serde_json::from_str::<Vec<String>>(&s.to_string()).ok()).unwrap_or_default().into_iter().collect()
}

fn send_songs() {
    let Some(class) = link() else { return };
    let sending = sending();
    let out: Vec<(String, PathBuf)> = with_sync(|s| {
        let Some(m) = &s.manifest else { return Vec::new() };
        keep::to_send(m, &s.have, &sending)
            .into_iter()
            .filter_map(|id| s.files.get(id).map(|f| (id.to_string(), f.path.clone())))
            .collect()
    });
    for (id, path) in out {
        if !path.exists() {
            continue;
        }
        let id = NSString::from_str(&id);
        let p = NSString::from_str(&path.to_string_lossy());
        // SAFETY: our Swift class's class method taking a path and a song id.
        unsafe {
            let _: () = msg_send![class, sendSong: &*p, id: &*id];
        }
    }
}

/// Whether a manifest is still on its way to the watch.
fn manifest_on_its_way() -> bool {
    let Some(class) = link() else { return false };
    // SAFETY: our Swift class's class property returning a BOOL.
    let on: objc2::runtime::Bool = unsafe { msg_send![class, manifestOnItsWay] };
    on.as_bool()
}

fn save_have() {
    let Some(app) = APP.get() else { return };
    let ids: Vec<String> = with_sync(|s| s.have.iter().cloned().collect());
    let db = app.state::<DbHandle>().inner().clone();
    tauri::async_runtime::spawn(async move {
        let json = serde_json::to_string(&ids).unwrap_or_else(|_| "[]".into());
        let _ = db.write_async(move |c| crate::db::store::kv_set(c, KEY_HAVE, &json)).await;
    });
}

/// The watch said which songs it holds.
pub fn have(ids: Vec<String>, rev: u64) {
    let stale = with_sync(|s| {
        s.have = ids.into_iter().collect();
        s.manifest.as_ref().is_some_and(|m| m.rev > rev)
    });
    save_have();
    if stale && !manifest_on_its_way() {
        // The watch hasn't the newest manifest and none is coming: send it again.
        with_sync(|s| s.manifest = None);
    }
    kick();
}

/// A transfer to the watch failed: try again in a while.
#[unsafe(no_mangle)]
pub extern "C" fn platter_watch_kick() {
    if APP.get().is_none() {
        return;
    }
    tauri::async_runtime::spawn(async {
        tokio::time::sleep(RETRY_AFTER).await;
        kick();
    });
}

/// A song reached the watch.
///
/// # Safety
/// `id` is a NUL-terminated string or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn platter_watch_sent(id: *const std::ffi::c_char) {
    if id.is_null() {
        return;
    }
    // SAFETY: the caller passes a NUL-terminated string.
    let id = unsafe { std::ffi::CStr::from_ptr(id) }.to_string_lossy().into_owned();
    with_sync(|s| s.have.insert(id));
    save_have();
}

/// The session with a watch came up: the plan goes again. What it holds
/// stays known, and the watch says it again soon.
pub fn reset() {
    with_sync(|s| s.manifest = None);
    kick();
}

pub async fn keep_item(app: &AppHandle<Wry>, item: Kept) -> Result<String, String> {
    let db = app.state::<DbHandle>().inner().clone();
    let k = item.clone();
    db.write_async(move |c| keep::keep(c, k)).await.map_err(|e| e.to_string())?;
    let downloads = app.state::<Downloads>().inner().clone();
    if !downloads.is_on(item.key()).await.unwrap_or(false) {
        downloads.add(item.key(), item.title.clone(), None).await.map_err(|_| "It couldn't be downloaded on the iPhone.".to_string())?;
    }
    kick();
    Ok(w::NOTHING.to_string())
}

pub async fn unkeep_item(app: &AppHandle<Wry>, kind: ItemKind, id: String) -> Result<String, String> {
    let db = app.state::<DbHandle>().inner().clone();
    db.write_async(move |c| keep::unkeep(c, kind, &id)).await.map_err(|e| e.to_string())?;
    kick();
    Ok(w::NOTHING.to_string())
}

/// Plays on the watch go in the listening history and to the server, as
/// plays on the phone do: none in a private session, and none to the
/// server with "report plays" off.
pub async fn played(app: &AppHandle<Wry>, plays: Vec<WatchPlay>) -> Result<String, String> {
    let (private, reporting) = match app.try_state::<crate::tracking::TrackingSettings>() {
        Some(t) => (t.private_session.load(Ordering::Relaxed), t.report_plays.load(Ordering::Relaxed)),
        None => (false, true),
    };
    if plays.is_empty() || private {
        return Ok(w::NOTHING.to_string());
    }
    let db = app.state::<DbHandle>().inner().clone();
    // Each play that counts: its report waiting for the server, and the song.
    let queued: Vec<(i64, String, i64)> = db
        .write_async(move |c| {
            let mut out = Vec::new();
            for p in &plays {
                let duration_ms = crate::db::queries::tracks_by_ids(c, std::slice::from_ref(&p.id))?.first().map(|t| t.duration_ms).unwrap_or(0);
                let start = listens::PlayStart {
                    rating_key: p.id.clone(),
                    part_key: None,
                    started_at: p.started_at,
                    duration_ms,
                    context_kind: None,
                    context_id: None,
                    device: Some(WATCH_DEVICE.into()),
                    offline: true,
                };
                let id = listens::start_play(c, &start)?;
                let ended = p.started_at + p.listened_ms as i64;
                let counts = listens::end_play(c, id, ended, p.listened_ms, p.listened_ms, p.completed)?.scrobble_now;
                if counts && reporting {
                    // Queued first, so a slow server never loses it.
                    let report = listens::enqueue_report(
                        c,
                        &listens::NewReport {
                            play_id: Some(id),
                            kind: listens::ReportKind::Scrobble,
                            rating_key: p.id.clone(),
                            state: None,
                            time_ms: None,
                            duration_ms: None,
                            at: ended / 1000,
                        },
                    )?;
                    out.push((report, p.id.clone(), ended / 1000));
                }
            }
            Ok(out)
        })
        .await
        .map_err(|e| e.to_string())?;
    if let Some(backends) = app.try_state::<crate::backend::Backends>().map(|b| b.inner().clone()) {
        tauri::async_runtime::spawn(async move {
            for (report, track, at) in queued {
                let Ok(server) = backends.for_id(&track) else { continue };
                if server.plays().scrobble(&track, Some(at)).await.is_ok() {
                    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
                    let _ = db.write_async(move |c| listens::mark_sent(c, &[report], now)).await;
                }
            }
        });
    }
    Ok(w::NOTHING.to_string())
}

/// A like on the watch goes to Liked songs.
pub async fn set_like(app: &AppHandle<Wry>, id: String, liked: bool) -> Result<String, String> {
    let likes = app.try_state::<Likes>().map(|l| l.inner().clone()).ok_or("Likes aren't ready yet.")?;
    likes.set(vec![id], liked).await.map_err(|_| "The like didn't go through.".to_string())?;
    Ok(w::NOTHING.to_string())
}
