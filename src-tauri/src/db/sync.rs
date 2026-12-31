//! Library sync engine.
//!
//! - **First / full sync**: pages artists (8), albums (9), tracks (10) at
//!   [`PAGE_SIZE`] per page, one transaction per page, so everything synced so
//!   far is browsable while the rest loads. Every row is stamped with the
//!   run's generation; after a complete pass, rows not stamped are deleted.
//! - **Incremental**: items changed since the last sync (minus a skew
//!   margin), then deletion detection by comparing id sets.
//! - **Weekly full re-sync**: a run becomes full when the last full sync is
//!   older than [`FULL_RESYNC_AFTER_S`].
//! - **Library replaced**: the section uuid changed → wipe and rebuild.
//! - **No music library**: no music section → [`SyncOutcome::NoMusicLibrary`].
//!
//! Runs on a tokio task; DB writes go to the blocking pool. Cancellable
//! between pages. Progress goes to [`DbEvents::sync_progress`] and the
//! `sync_status` command; `library://changed` is throttled to one per
//! [`CHANGED_THROTTLE`] during long syncs plus one at the end.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use rusqlite::OptionalExtension;

use crate::error::{AppError, AppResult};
use crate::model::{Album, Artist, Track};

use super::DbHandle;
use super::queries::now_s;
use super::source::{ItemKind, LibrarySource, MusicSection};
use super::store::{self, SyncState};
use super::types::{SyncOutcome, SyncPhase, SyncStatus};

pub const PAGE_SIZE: u64 = 500;
pub const FULL_RESYNC_AFTER_S: i64 = 7 * 24 * 3600;
/// Re-fetch a little before the last sync to cover clock skew and items
/// that changed while the previous sync ran.
const INCREMENTAL_SKEW_S: i64 = 120;
const HISTORY_PAGES: u64 = 2;
const CHANGED_THROTTLE: Duration = Duration::from_secs(2);
const SELECTED_SECTION_KEY: &str = "library.sectionId";

#[derive(Default)]
pub(crate) struct SyncController {
    status: Mutex<SyncStatus>,
    running: AtomicBool,
    cancel: Mutex<Option<Arc<AtomicBool>>>,
}

impl SyncController {
    pub fn status(&self) -> SyncStatus {
        self.status.lock().clone()
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    pub fn cancel(&self) {
        if let Some(c) = self.cancel.lock().as_ref() {
            c.store(true, Ordering::Release);
        }
    }
}

/// Spawn a background sync. Returns `false` if one is already running.
pub(crate) fn spawn(db: DbHandle, source: Arc<dyn LibrarySource>, full: bool) -> bool {
    if db.inner.sync.running.swap(true, Ordering::AcqRel) {
        return false;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    *db.inner.sync.cancel.lock() = Some(cancel.clone());
    let running = Running(db.clone());
    tokio::spawn(async move {
        let _running = running;
        let res = run_inner(db.clone(), source, full, cancel).await;
        if let Err(e) = res {
            tracing::warn!("library sync failed: {e}");
        }
    });
    true
}

/// Clears the running flag when a sync ends, however it ends (a panic
/// too), so a later sync can start.
struct Running(DbHandle);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.inner.sync.running.store(false, Ordering::Release);
        *self.0.inner.sync.cancel.lock() = None;
    }
}

/// Run a sync to completion on the current task.
pub(crate) async fn run(
    db: DbHandle,
    source: Arc<dyn LibrarySource>,
    full: bool,
    cancel: Arc<AtomicBool>,
) -> AppResult<SyncOutcome> {
    if db.inner.sync.running.swap(true, Ordering::AcqRel) {
        return Err(AppError::Invalid("a sync is already running".into()));
    }
    *db.inner.sync.cancel.lock() = Some(cancel.clone());
    let _running = Running(db.clone());
    run_inner(db.clone(), source, full, cancel).await
}

struct Ctx {
    db: DbHandle,
    source: Arc<dyn LibrarySource>,
    cancel: Arc<AtomicBool>,
    last_changed_emit: Mutex<Option<Instant>>,
    last_sync_at: Option<i64>,
    /// Which library's rows this run reads and removes (`store::MAIN_SRC`
    /// for the connected server's main library).
    src: String,
    /// The server whose playlists this run mirrors: None for none (another
    /// library on a server already done), Some(None) for every playlist (no
    /// server tags, tests), Some(Some(tag)) for that server's.
    playlists: Option<Option<String>>,
}

/// A library besides the connected server's main one (Settings, Library and lyrics).
#[derive(Clone)]
pub struct ExtraLibrary {
    /// `store::src_of(tag, section)`.
    pub src: String,
    /// The server's tag (`crate::sid`).
    pub tag: String,
    /// Reads that one library from its server.
    pub source: Arc<dyn LibrarySource>,
}

impl Ctx {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    fn progress(&self, phase: SyncPhase, done: u64, total: u64) {
        let status = SyncStatus { phase, done, total, last_sync_at: self.last_sync_at };
        *self.db.inner.sync.status.lock() = status.clone();
        if let Some(ev) = self.db.events() {
            ev.sync_progress(&status);
        }
    }

    /// Library rows changed: bump the generation and maybe tell the UI.
    fn changed(&self, force: bool) {
        self.db.bump_generation();
        let mut last = self.last_changed_emit.lock();
        let due = force || last.is_none_or(|t| t.elapsed() >= CHANGED_THROTTLE);
        if due {
            *last = Some(Instant::now());
            if let Some(ev) = self.db.events() {
                ev.library_changed();
            }
        }
    }
}

async fn run_inner(
    db: DbHandle,
    source: Arc<dyn LibrarySource>,
    full: bool,
    cancel: Arc<AtomicBool>,
) -> AppResult<SyncOutcome> {
    // A cache from before server tags gets them first, so rows read now
    // update the same rows instead of adding copies.
    if db.ids_pending()
        && let Some(tag) = source.server_tag().await
    {
        let db2 = db.clone();
        tokio::task::spawn_blocking(move || db2.qualify_legacy(&tag))
            .await
            .map_err(|e| AppError::Internal(format!("id rewrite: {e}")))??;
    }
    let prev = db.read_async(store::sync_state).await?;
    let main_tag = source.server_tag().await;
    let ctx = Ctx {
        db: db.clone(),
        source,
        cancel: cancel.clone(),
        last_changed_emit: Mutex::new(None),
        last_sync_at: prev.as_ref().and_then(|p| p.last_sync_at),
        src: store::MAIN_SRC.to_string(),
        playlists: Some(main_tag.clone()),
    };
    let res = run_ctx(&ctx, prev, full).await;
    if res.as_ref().is_ok_and(|o| !matches!(o, SyncOutcome::Cancelled)) {
        sync_extra_libraries(&db, main_tag.as_deref(), full, &cancel).await;
        // Imported plays of songs the library just gained count as theirs.
        let ranks = db.source_ranks();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
        let _ = db
            .write_async(move |c| {
                crate::import::played::keep_up(c, ranks, now);
                // Songs that came back (an upgraded copy, a re-tag) aren't gone.
                if let Err(e) = super::gone::reconcile(c, now / 1000) {
                    tracing::warn!(error = %e, "gone songs: reconcile failed");
                }
                Ok(())
            })
            .await;
    }
    // Always settle back to idle, even on error.
    let last = db.read_async(store::sync_state).await.ok().flatten().and_then(|s| s.last_sync_at);
    let idle = SyncStatus { phase: SyncPhase::Idle, done: 0, total: 0, last_sync_at: last };
    *db.inner.sync.status.lock() = idle.clone();
    if let Some(ev) = db.events() {
        ev.sync_progress(&idle);
        if let Ok(outcome) = &res {
            if !matches!(outcome, SyncOutcome::Cancelled) {
                ev.library_changed();
            }
            ev.sync_outcome(outcome);
        }
    }
    res
}

/// Sync every other included library after the main one, then drop the
/// rows of libraries no longer included and find what's the same on more
/// than one server (db::merge). A library that fails is logged and skipped.
async fn sync_extra_libraries(db: &DbHandle, main_tag: Option<&str>, full: bool, cancel: &Arc<AtomicBool>) {
    // The main library is synced already, whatever the list says.
    let main_src = match (main_tag, db.read_async(store::sync_state).await.ok().flatten()) {
        (Some(t), Some(st)) => Some(store::src_of(t, &st.section_id)),
        _ => None,
    };
    let extras: Vec<ExtraLibrary> = db.extra_libraries().into_iter().filter(|l| Some(&l.src) != main_src.as_ref()).collect();
    let mut playlists_done: HashSet<String> = main_tag.map(str::to_string).into_iter().collect();
    for lib in &extras {
        if cancel.load(Ordering::Acquire) {
            return;
        }
        let src = lib.src.clone();
        let prev = match db.read_async(move |c| store::sync_state_in(c, &src)).await {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!("library {} not synced: {e}", lib.src);
                continue;
            }
        };
        let ctx = Ctx {
            db: db.clone(),
            source: lib.source.clone(),
            cancel: cancel.clone(),
            last_changed_emit: Mutex::new(None),
            last_sync_at: prev.as_ref().and_then(|p| p.last_sync_at),
            src: lib.src.clone(),
            playlists: playlists_done.insert(lib.tag.clone()).then(|| Some(lib.tag.clone())),
        };
        match run_ctx(&ctx, prev, full).await {
            Ok(outcome) => tracing::info!(src = %lib.src, ?outcome, "other library synced"),
            Err(e) => tracing::warn!("library {} not synced: {e}", lib.src),
        }
    }
    let keep: Vec<String> = extras.iter().map(|l| l.src.clone()).collect();
    // Without the main server's tag there's no telling whose playlists are whose.
    let tags: Option<Vec<String>> = main_tag.map(|_| playlists_done.into_iter().collect());
    let merged = db
        .write_async(move |c| {
            let tx = c.transaction()?;
            let dropped = store::drop_libraries_except(&tx, &keep)?;
            if let Some(tags) = &tags {
                store::drop_playlists_except(&tx, tags)?;
            }
            // Going through the whole library again takes seconds on a
            // phone: only when its rows changed since the last time.
            if !store::derived_current(&tx)? {
                super::merge::rebuild(&tx)?;
                crate::identity::index::rebuild(&tx)?;
                crate::archive::refresh_all(&tx)?;
                store::set_derived_current(&tx)?;
            }
            tx.commit()?;
            Ok(dropped)
        })
        .await;
    match merged {
        Ok(n) if n > 0 => tracing::info!(rows = n, "libraries no longer included removed"),
        Ok(_) => {}
        Err(e) => tracing::warn!("libraries not merged: {e}"),
    }
}

async fn pick_section(ctx: &Ctx, prev: Option<&SyncState>) -> AppResult<Option<MusicSection>> {
    let sections = ctx.source.music_sections().await?;
    if sections.is_empty() {
        return Ok(None);
    }
    if ctx.src != store::MAIN_SRC {
        // The source reads one library; it's the only section it lists.
        return Ok(sections.into_iter().next());
    }
    let wanted = ctx.db.read_async(|c| store::kv_get(c, SELECTED_SECTION_KEY)).await?;
    let by_id = |id: &str| sections.iter().find(|s| s.id == id).cloned();
    Ok(wanted
        .as_deref()
        .and_then(by_id)
        .or_else(|| prev.and_then(|p| sections.iter().find(|s| s.uuid == p.section_uuid).cloned()))
        .or_else(|| prev.and_then(|p| by_id(&p.section_id)))
        .or_else(|| sections.first().cloned()))
}

async fn run_ctx(ctx: &Ctx, prev: Option<SyncState>, full: bool) -> AppResult<SyncOutcome> {
    let started = now_s();
    let Some(section) = pick_section(ctx, prev.as_ref()).await? else {
        return Ok(SyncOutcome::NoMusicLibrary);
    };

    let replaced = prev.as_ref().is_some_and(|p| p.section_uuid != section.uuid);
    if replaced {
        tracing::info!(old = ?prev.as_ref().map(|p| &p.section_uuid), new = %section.uuid, "library replaced; rebuilding cache");
        let src = ctx.src.clone();
        ctx.db
            .write_async(move |c| {
                let tx = c.transaction()?;
                store::wipe_library_in(&tx, &src)?;
                tx.commit()?;
                Ok(())
            })
            .await?;
        ctx.changed(true);
    }
    let prev = if replaced { None } else { prev };

    let weekly_due = prev
        .as_ref()
        .is_none_or(|p| p.last_full_sync_at.is_none_or(|t| started - t >= FULL_RESYNC_AFTER_S));
    let do_full = full || weekly_due || prev.as_ref().and_then(|p| p.last_sync_at).is_none();

    let mut state = prev.clone().unwrap_or(SyncState {
        section_id: section.id.clone(),
        section_uuid: section.uuid.clone(),
        section_title: Some(section.title.clone()),
        last_sync_at: None,
        last_full_sync_at: None,
        generation: 0,
    });
    state.section_id = section.id.clone();
    state.section_uuid = section.uuid.clone();
    state.section_title = Some(section.title.clone());

    let outcome = if do_full {
        state.generation += 1;
        // Record the section before paging so a restart mid-sync knows it.
        {
            let (s, src) = (state.clone(), ctx.src.clone());
            ctx.db.write_async(move |c| store::put_sync_state_in(c, &src, &s)).await?;
        }
        match full_pass(ctx, &section.id, state.generation).await? {
            None => return Ok(SyncOutcome::Cancelled),
            Some((artists, albums, tracks, deleted)) => {
                state.last_full_sync_at = Some(started);
                if replaced {
                    SyncOutcome::LibraryReplaced { artists, albums, tracks }
                } else {
                    SyncOutcome::Full { artists, albums, tracks, deleted }
                }
            }
        }
    } else {
        let since = state.last_sync_at.unwrap_or(0) - INCREMENTAL_SKEW_S;
        match incremental_pass(ctx, &section.id, since, state.generation).await? {
            None => return Ok(SyncOutcome::Cancelled),
            Some((changed, deleted)) => SyncOutcome::Incremental { changed, deleted },
        }
    };

    // The library pass is done: remember it now, so trouble with history
    // or playlists below doesn't send every later sync back to a full pass.
    state.last_sync_at = Some(started);
    let (s, src) = (state.clone(), ctx.src.clone());
    ctx.db.write_async(move |c| store::put_sync_state_in(c, &src, &s)).await?;

    if ctx.cancelled() {
        return Ok(SyncOutcome::Cancelled);
    }
    if let Err(e) = sync_history(ctx, &section.id).await {
        tracing::warn!("play history not synced: {e}");
    }
    if let Some(owner) = &ctx.playlists
        && let Err(e) = sync_playlists(ctx, do_full, owner.as_deref()).await
    {
        tracing::warn!("playlists not synced: {e}");
    }
    // Ratings changed in other Plex apps don't always show in updatedAt.
    if let Err(e) = sync_ratings(ctx, &section.id).await {
        tracing::warn!("ratings not synced: {e}");
    }
    ctx.changed(true);
    // Build the typo vocabulary now so the first search doesn't pay for it.
    let db = ctx.db.clone();
    if let Err(e) = ctx.db.read_async(move |c| super::search::warm(&db, c)).await {
        tracing::warn!("search vocab warm-up: {e}");
    }
    Ok(outcome)
}

/// Returns `None` when cancelled.
async fn full_pass(ctx: &Ctx, section_id: &str, gen_: i64) -> AppResult<Option<(u64, u64, u64, u64)>> {
    let mut counts = [0u64; 3];
    let mut short = false;
    for (i, kind) in [ItemKind::Artist, ItemKind::Album, ItemKind::Track].into_iter().enumerate() {
        let phase = match kind {
            ItemKind::Artist => SyncPhase::Artists,
            ItemKind::Album => SyncPhase::Albums,
            ItemKind::Track => SyncPhase::Tracks,
        };
        let total = ctx.source.count(section_id, kind).await?;
        ctx.progress(phase, 0, total);
        let mut done = 0u64;
        loop {
            if ctx.cancelled() {
                return Ok(None);
            }
            let n = fetch_and_store_page(ctx, section_id, kind, done, gen_).await?;
            if n == 0 {
                break;
            }
            done += n;
            ctx.progress(phase, done, total.max(done));
            ctx.changed(false);
            if n < PAGE_SIZE {
                break;
            }
        }
        counts[i] = done;
        if done < total {
            // The server said there were more than it handed over (still
            // scanning, a capped page): nothing gets deleted this time.
            tracing::warn!(?kind, done, total, "sync: server returned fewer items than it counted; skipping deletions");
            short = true;
        }
        if kind == ItemKind::Album {
            ctx.db
                .write_async(|c| {
                    let tx = c.transaction()?;
                    store::refresh_artist_recency(&tx)?;
                    tx.commit()?;
                    Ok(())
                })
                .await?;
        }
    }
    if ctx.cancelled() {
        return Ok(None);
    }
    if short {
        return Ok(Some((counts[0], counts[1], counts[2], 0)));
    }
    let src = ctx.src.clone();
    let deleted = ctx
        .db
        .write_async(move |c| {
            let tx = c.transaction()?;
            let mut n = 0;
            for k in [ItemKind::Track, ItemKind::Album, ItemKind::Artist] {
                n += store::delete_unseen_in(&tx, k, gen_, &src)?;
            }
            tx.commit()?;
            Ok(n)
        })
        .await?;
    Ok(Some((counts[0], counts[1], counts[2], deleted)))
}

async fn fetch_and_store_page(
    ctx: &Ctx,
    section_id: &str,
    kind: ItemKind,
    start: u64,
    gen_: i64,
) -> AppResult<u64> {
    match kind {
        ItemKind::Artist => {
            let items = ctx.source.artists(section_id, start, PAGE_SIZE).await?;
            note_broken_tags(&items, &[], &[]);
            let n = items.len() as u64;
            let src = ctx.src.clone();
            ctx.db.write_async(move |c| {
                let tx = c.transaction()?;
                store::upsert_artists_in(&tx, &items, gen_, &src)?;
                tx.commit()?;
                Ok(())
            })
            .await?;
            Ok(n)
        }
        ItemKind::Album => {
            let items = ctx.source.albums(section_id, start, PAGE_SIZE).await?;
            note_broken_tags(&[], &items, &[]);
            let n = items.len() as u64;
            let src = ctx.src.clone();
            ctx.db.write_async(move |c| {
                let tx = c.transaction()?;
                store::upsert_albums_in(&tx, &items, gen_, &src)?;
                tx.commit()?;
                Ok(())
            })
            .await?;
            Ok(n)
        }
        ItemKind::Track => {
            let items = ctx.source.tracks(section_id, start, PAGE_SIZE).await?;
            note_broken_tags(&[], &[], &items);
            let n = items.len() as u64;
            let src = ctx.src.clone();
            ctx.db.write_async(move |c| {
                let tx = c.transaction()?;
                store::upsert_tracks_in(&tx, &items, gen_, &src)?;
                tx.commit()?;
                Ok(())
            })
            .await?;
            Ok(n)
        }
    }
}

/// Most items named in the log for a broken character in one run (past that
/// the log has made its point).
const BROKEN_NOTED_MAX: usize = 1000;
/// Items already named in the log for a broken character this run.
static BROKEN_NOTED: std::sync::LazyLock<Mutex<HashSet<String>>> = std::sync::LazyLock::new(Default::default);

/// Names in the log, once per item per run, each item whose name came from
/// the server with a broken character (read as U+FFFD), so the tag can be
/// found and fixed without the warning coming back on every sync.
fn note_broken_tags(artists: &[Artist], albums: &[Album], tracks: &[Track]) {
    for a in artists {
        note_broken("artist", &a.id, &[("name", &a.title), ("sort name", &a.sort_title)]);
    }
    for a in albums {
        note_broken("album", &a.id, &[("title", &a.title), ("sort title", &a.sort_title)]);
    }
    for t in tracks {
        note_broken("track", &t.id, &[("title", &t.title), ("track artist", t.track_artist.as_deref().unwrap_or(""))]);
    }
}

/// True when this call logged the item (first time this run).
fn note_broken(kind: &str, id: &str, fields: &[(&str, &str)]) -> bool {
    let Some((field, text)) = fields.iter().find(|(_, t)| t.contains('\u{fffd}')) else {
        return false;
    };
    {
        let mut noted = BROKEN_NOTED.lock();
        if noted.len() >= BROKEN_NOTED_MAX || !noted.insert(format!("{kind}:{id}")) {
            return false;
        }
    }
    tracing::warn!(kind, id, field, text, "a tag has a broken character; it shows as a replacement mark until the tag is fixed");
    true
}

/// Whether the server has exactly as many of `kind` as this library does here.
async fn same_count(ctx: &Ctx, section_id: &str, kind: ItemKind) -> AppResult<bool> {
    if !ctx.source.exact_counts() {
        return Ok(false);
    }
    let there = ctx.source.count(section_id, kind).await?;
    let src = ctx.src.clone();
    let here = ctx.db.read_async(move |c| store::count_in(c, kind, &src)).await?;
    Ok(there == here)
}

/// Returns `None` when cancelled.
async fn incremental_pass(ctx: &Ctx, section_id: &str, since: i64, gen_: i64) -> AppResult<Option<(u64, u64)>> {
    ctx.progress(SyncPhase::Incremental, 0, 0);
    let changes = ctx.source.changed_since(section_id, since).await?;
    let changed = (changes.artists.len() + changes.albums.len() + changes.tracks.len()) as u64;
    note_broken_tags(&changes.artists, &changes.albums, &changes.tracks);
    ctx.progress(SyncPhase::Incremental, 0, changed);
    if ctx.cancelled() {
        return Ok(None);
    }
    if changed > 0 {
        let src = ctx.src.clone();
        ctx.db
            .write_async(move |c| {
                let tx = c.transaction()?;
                store::upsert_artists_in(&tx, &changes.artists, gen_, &src)?;
                store::upsert_albums_in(&tx, &changes.albums, gen_, &src)?;
                store::upsert_tracks_in(&tx, &changes.tracks, gen_, &src)?;
                if !changes.albums.is_empty() {
                    store::refresh_artist_recency(&tx)?;
                }
                tx.commit()?;
                Ok(())
            })
            .await?;
        ctx.progress(SyncPhase::Incremental, changed, changed);
        ctx.changed(true);
    }

    // Deletions: compare id sets per kind.
    let mut keep = Vec::with_capacity(3);
    for kind in [ItemKind::Track, ItemKind::Album, ItemKind::Artist] {
        if ctx.cancelled() {
            return Ok(None);
        }
        // What was added is in here by now, so the same number on both
        // sides means nothing was removed. One small question instead of
        // every id, which for a big library is most of what a sync
        // downloads. The weekly full sync still compares every item.
        if same_count(ctx, section_id, kind).await? {
            continue;
        }
        let ids: HashSet<String> = ctx.source.all_ids(section_id, kind).await?.into_iter().collect();
        keep.push((kind, ids));
    }
    if keep.is_empty() {
        return Ok(Some((changed, 0)));
    }
    let src = ctx.src.clone();
    let deleted = ctx
        .db
        .write_async(move |c| {
            let tx = c.transaction()?;
            let mut n = 0;
            for (kind, ids) in &keep {
                n += store::delete_missing_in(&tx, *kind, ids, &src)?;
            }
            tx.commit()?;
            Ok(n)
        })
        .await?;
    if deleted > 0 {
        ctx.changed(true);
    }
    Ok(Some((changed, deleted)))
}

async fn sync_history(ctx: &Ctx, section_id: &str) -> AppResult<()> {
    for page in 0..HISTORY_PAGES {
        let items = ctx.source.history(section_id, page * PAGE_SIZE, PAGE_SIZE).await?;
        let n = items.len() as u64;
        if n > 0 {
            ctx.db
                .write_async(move |c| {
                    let tx = c.transaction()?;
                    store::insert_history(&tx, &items)?;
                    tx.commit()?;
                    Ok(())
                })
                .await?;
        }
        if n < PAGE_SIZE {
            break;
        }
    }
    Ok(())
}

async fn sync_playlists(ctx: &Ctx, force_items: bool, owner: Option<&str>) -> AppResult<()> {
    let owner = owner.map(str::to_string);
    let lists = ctx.source.playlists().await?;
    let stale = ctx
        .db
        .write_async(move |c| {
            let tx = c.transaction()?;
            let stale = store::replace_playlists_in(&tx, &lists, force_items, owner.as_deref())?;
            tx.commit()?;
            Ok(stale)
        })
        .await?;
    for id in stale {
        if ctx.cancelled() {
            break;
        }
        let items = match ctx.source.playlist_entries(&id).await {
            Ok(items) => items,
            // Orphaned smart playlists (left over from a deleted library)
            // answer 500 every time; a server having a bad moment answers
            // 500 once. Gone, or failing on two syncs in a row: drop it
            // (unless it has edits made here). Otherwise keep it as it was.
            Err(e @ (AppError::Server(_) | AppError::NotFound(_))) => {
                let gone = matches!(e, AppError::NotFound(_));
                let pid = id.clone();
                let dropped = ctx
                    .db
                    .write_async(move |c| {
                        let tx = c.transaction()?;
                        let failed_before = store::playlist_failed(&tx, &pid, true)?;
                        let local = store::playlists_with_local_changes(&tx)?.contains(&pid);
                        let drop = (gone || failed_before) && !local;
                        if drop {
                            // Kept out until it changes on the server, so the
                            // next playlist list doesn't bring it back to fail again.
                            let updated_at: Option<i64> = tx
                                .query_row("SELECT updated_at FROM playlists WHERE id = ?1", [&pid], |r| r.get(0))
                                .optional()?
                                .flatten();
                            if gone {
                                crate::db::playlists::keep_deleted(&tx, &pid, true)?;
                            }
                            tx.execute("DELETE FROM playlists WHERE id = ?1", [&pid])?;
                            store::playlist_failed(&tx, &pid, false)?;
                            store::set_playlist_unlistable(&tx, &pid, Some(updated_at))?;
                        }
                        tx.commit()?;
                        Ok(drop)
                    })
                    .await?;
                // Usually a Plex smart playlist its server can't list (Plex answers 500), so a
                // note, not a warning; a second failure in a row drops it.
                if dropped {
                    tracing::info!("playlist {id} left out until it changes on the server: the server couldn't list it twice ({})", e.kind());
                } else {
                    tracing::debug!("playlist {id} skipped: the server couldn't list it ({})", e.kind());
                }
                continue;
            }
            Err(e) => return Err(e),
        };
        ctx.db
            .write_async(move |c| {
                let tx = c.transaction()?;
                store::playlist_failed(&tx, &id, false)?;
                // An edit made here while the items were loading wins.
                if !store::playlists_with_local_changes(&tx)?.contains(&id) {
                    store::set_playlist_items(&tx, &id, &items)?;
                }
                tx.commit()?;
                Ok(())
            })
            .await?;
    }
    Ok(())
}

async fn sync_ratings(ctx: &Ctx, section_id: &str) -> AppResult<()> {
    let Some(rated) = ctx.source.liked_tracks(section_id).await? else { return Ok(()) };
    let src = ctx.src.clone();
    let changed = ctx
        .db
        .write_async(move |c| {
            let tx = c.transaction()?;
            let changed = super::likes::apply_rated_in(&tx, &rated, &src)?;
            tx.commit()?;
            Ok(changed)
        })
        .await?;
    if !changed.is_empty() {
        tracing::debug!(n = changed.len(), "ratings changed in Plex");
    }
    Ok(())
}

/// Choose which music section to mirror (multi-library servers). Takes
/// effect on the next sync; a different section counts as "library
/// replaced" and rebuilds the cache.
pub fn select_section(db: &DbHandle, section_id: &str) -> AppResult<()> {
    db.write(|c| store::kv_set(c, SELECTED_SECTION_KEY, section_id))
}

/// The section chosen with [`select_section`], if any.
pub fn selected_section(db: &DbHandle) -> Option<String> {
    db.read(|c| store::kv_get(c, SELECTED_SECTION_KEY)).ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_broken_tag_is_named_once_per_item() {
        let broken = [("title", "Fire \u{fffd}")];
        assert!(note_broken("track", "broken-once-1", &broken));
        assert!(!note_broken("track", "broken-once-1", &broken), "not again on the next sync");
        assert!(note_broken("album", "broken-once-1", &broken), "another kind is another item");
        assert!(!note_broken("track", "broken-once-2", &[("title", "Fine")]));
    }
}
