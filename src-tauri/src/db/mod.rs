//! SQLite cache, FTS5 search index and library sync (specs 03, 05, 06).
//!
//! Layout:
//! - [`schema`]   connection setup (WAL, pragmas) and versioned migrations
//! - [`source`]   the `LibrarySource` / `ArtFetcher` traits the integrator
//!   implements with the Plex client (this module never depends on `plex/`)
//! - [`store`]    row mapping and upserts
//! - [`queries`]  every Library read in docs/IPC.md
//! - [`popular`]  Popular ranking and credited-artist tracks
//! - [`sync`]     first / incremental / weekly full sync, deletions, library
//!   replaced detection
//! - [`search`]   local search
//! - [`listens`]  local listen log + offline report queue
//! - [`history`]  the Recents page: listening sessions from the listen log
//! - [`playlists`] local playlist edits + the queue of edits for Plex
//! - [`likes`]    liked tracks (Plex ratings) + the queue of rating writes
//! - [`artcache`] artwork disk cache (LRU, size cap, request coalescing)
//! - [`commands`] Tauri command fns (registered by the integrator in lib.rs)
//!
//! Units: library timestamps (`added_at`, `last_viewed_at`, history
//! `viewed_at`) are unix **seconds** as Plex returns them; listen-log and
//! report-queue timestamps are unix **milliseconds**.

pub mod artcache;
pub mod commands;
pub mod credits;
pub mod gone;
pub mod history;
pub mod likes;
pub mod listens;
pub mod live;
pub mod merge;
pub mod playlists;
pub mod popular;
pub mod qualify;
pub mod queries;
pub mod records;
#[cfg(test)]
mod records_tests;
pub mod release;
pub mod schema;
pub mod search;
pub mod searchtext;
pub mod similar;
pub mod source;
pub mod store;
pub mod sync;
pub mod trackaudio;
pub mod types;

#[cfg(test)]
pub(crate) mod fake;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod libraries_tests;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

use parking_lot::Mutex;
use rusqlite::Connection;

use crate::error::{AppError, AppResult};

pub use artcache::ArtCache;
pub use release::release_section;
pub use source::{ArtFetcher, DbEvents, LibrarySource, RemoteHits, RemoteSearch, SimilarArtist};
pub use types::*;

/// Number of idle read connections kept around.
const READ_POOL_MAX: usize = 4;

/// Shared database handle. Cheap to clone; manage one in Tauri state.
///
/// Writes (sync, listen log, recent searches) go through a single writer
/// connection behind a mutex. Reads use a small pool of read-only
/// connections; with WAL they never wait on a long sync write.
#[derive(Clone)]
pub struct DbHandle {
    inner: Arc<Inner>,
}

struct Inner {
    path: PathBuf,
    writer: Mutex<Connection>,
    readers: Mutex<Vec<Connection>>,
    /// Bumped after every committed library write; search uses it to know
    /// when its in-memory vocabulary is stale.
    generation: AtomicU64,
    pub(crate) sync: sync::SyncController,
    source: Mutex<Option<Arc<dyn LibrarySource>>>,
    events: Mutex<Option<Arc<dyn DbEvents>>>,
    remote: Mutex<Option<Arc<dyn RemoteSearch>>>,
    pub(crate) vocab: search::VocabCache,
    /// Popular ranks by your own plays only (Settings).
    popular_by_plays: AtomicBool,
    /// Names in track lines without a library artist get pages (Settings).
    link_featured: AtomicBool,
    search_typos: AtomicBool,
    /// How file tags shape the library (`tags::TagView` bits, Settings).
    tag_view: AtomicU8,
    /// Artist ids with a similar-artists fetch in flight (db::similar).
    similar_in_flight: Mutex<HashSet<String>>,
    /// Included libraries besides the main one (Settings, Library and lyrics).
    extra: Mutex<Vec<sync::ExtraLibrary>>,
    /// Which server the library shows (`merge::ServerView`, the sidebar
    /// switcher).
    server_view: Mutex<merge::ServerView>,
    /// How good a source each server is right now (`merge::Rank`), for
    /// choosing between copies of the same song.
    ranks: Mutex<std::collections::HashMap<String, merge::Rank>>,
}

/// What [`DbHandle::open_or_recover`] had to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Recovery {
    /// The old file was damaged and now sits at `broken`; this is a new cache.
    Fresh { broken: PathBuf, reason: String },
    /// The file was made by a newer version (schema `found`); it is used as is.
    Newer { found: i64 },
}

impl Recovery {
    /// What the user is told.
    pub fn message(&self) -> String {
        match self {
            Recovery::Fresh { .. } => "Your library cache was damaged, so Platter started a new one and is reading your library again. \
                 Likes and playlists are on your server; some settings on this computer may be back to their defaults."
                .into(),
            Recovery::Newer { .. } => "Your library cache was made by a newer version of Platter. \
                 Update Platter if anything looks wrong."
                .into(),
        }
    }
}

impl DbHandle {
    /// Open (or create) the database at `path` and run migrations.
    pub fn open(path: impl AsRef<Path>) -> AppResult<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut writer = schema::open_writer(&path)?;
        schema::migrate(&mut writer)?;
        if let Some(t) = qualify::legacy_tag(&writer)? {
            crate::sid::set_legacy(Some(t));
        }
        Ok(Self {
            inner: Arc::new(Inner {
                path,
                writer: Mutex::new(writer),
                readers: Mutex::new(Vec::new()),
                generation: AtomicU64::new(1),
                sync: sync::SyncController::default(),
                source: Mutex::new(None),
                events: Mutex::new(None),
                remote: Mutex::new(None),
                vocab: search::VocabCache::default(),
                popular_by_plays: AtomicBool::new(false),
                link_featured: AtomicBool::new(true),
                search_typos: AtomicBool::new(true),
                tag_view: AtomicU8::new(crate::tags::TagView::default().bits()),
                similar_in_flight: Mutex::new(HashSet::new()),
                extra: Mutex::new(Vec::new()),
                server_view: Mutex::new(merge::ServerView::All),
                ranks: Mutex::new(std::collections::HashMap::new()),
            }),
        })
    }

    /// [`Self::open`] for app start. A database file that is damaged or
    /// won't migrate is moved aside to `<name>.broken-<unix time>` (kept,
    /// not deleted) and a fresh cache starts in its place, so the app always
    /// opens; the library fills again on the next sync. A file another
    /// process holds, or a disk error, still fails as before. Returns what
    /// happened when it wasn't a plain open, for a message.
    pub fn open_or_recover(path: impl AsRef<Path>) -> AppResult<(Self, Option<Recovery>)> {
        let path = path.as_ref().to_path_buf();
        let found = match schema::probe(&path) {
            Ok(v) => v,
            Err(schema::ProbeError::Unavailable(e)) => return Err(e),
            Err(schema::ProbeError::Damaged(reason)) => return Self::start_fresh(&path, reason),
        };
        match Self::open(&path) {
            Ok(h) if found > schema::SCHEMA_VERSION => {
                tracing::warn!(found, ours = schema::SCHEMA_VERSION, "library cache is from a newer Platter; using it as is");
                Ok((h, Some(Recovery::Newer { found })))
            }
            Ok(h) => Ok((h, None)),
            Err(e) if schema::is_unavailable(&e) => Err(e),
            Err(e) => {
                let check = schema::quick_check(&path);
                Self::start_fresh(&path, format!("{e} (integrity check: {check})"))
            }
        }
    }

    fn start_fresh(path: &Path, reason: String) -> AppResult<(Self, Option<Recovery>)> {
        let broken = schema::quarantine(path)?;
        tracing::error!(%reason, broken = %broken.display(), "library cache could not be opened; starting a fresh one");
        let h = Self::open(path)?;
        Ok((h, Some(Recovery::Fresh { broken, reason })))
    }

    /// The included libraries besides the main one. Takes effect on the
    /// next sync, which also drops the rows of libraries left out.
    pub fn set_extra_libraries(&self, libs: Vec<sync::ExtraLibrary>) {
        *self.inner.extra.lock() = libs;
    }

    pub fn extra_libraries(&self) -> Vec<sync::ExtraLibrary> {
        self.inner.extra.lock().clone()
    }

    /// Show one server's music, or every included server's merged.
    pub fn set_server_view(&self, view: merge::ServerView) {
        *self.inner.server_view.lock() = view;
    }

    pub fn server_view(&self) -> merge::ServerView {
        self.inner.server_view.lock().clone()
    }

    /// How good a source a server is now (its connection; None forgets it).
    pub fn set_source_rank(&self, tag: &str, rank: Option<merge::Rank>) {
        let mut r = self.inner.ranks.lock();
        match rank {
            Some(k) => {
                r.insert(tag.to_string(), k);
            }
            None => {
                r.remove(tag);
            }
        }
    }

    pub fn source_ranks(&self) -> std::collections::HashMap<String, merge::Rank> {
        self.inner.ranks.lock().clone()
    }

    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// Put the server tag on the ids of a cache from before tags (once; see
    /// [`qualify`]). The tag becomes the one older plain ids resolve to.
    pub fn qualify_legacy(&self, tag: &str) -> AppResult<usize> {
        let started = std::time::Instant::now();
        let n = {
            let mut w = self.inner.writer.lock();
            let n = qualify::qualify_legacy(&mut w, tag)?;
            if let Some(t) = qualify::legacy_tag(&w)? {
                crate::sid::set_legacy(Some(t));
            }
            n
        };
        if n > 0 {
            tracing::info!(rows = n, ms = started.elapsed().as_millis() as u64, "cache ids now carry their server");
            self.bump_generation();
        }
        Ok(n)
    }

    /// The rewrite in [`Self::qualify_legacy`] is still owed.
    pub fn ids_pending(&self) -> bool {
        self.read(qualify::pending).unwrap_or(false)
    }

    /// Plug in the Plex-backed library source (integrator).
    pub fn set_source(&self, source: Arc<dyn LibrarySource>) {
        *self.inner.source.lock() = Some(source);
    }

    pub fn source(&self) -> Option<Arc<dyn LibrarySource>> {
        self.inner.source.lock().clone()
    }

    /// Plug in the server search used while the first sync runs.
    pub fn set_remote_search(&self, remote: Arc<dyn RemoteSearch>) {
        *self.inner.remote.lock() = Some(remote);
    }

    pub(crate) fn remote_search(&self) -> Option<Arc<dyn RemoteSearch>> {
        self.inner.remote.lock().clone()
    }

    /// Plug in the event sink (an `AppHandle` implements [`DbEvents`]).
    pub fn set_events(&self, events: Arc<dyn DbEvents>) {
        *self.inner.events.lock() = Some(events);
    }

    pub(crate) fn events(&self) -> Option<Arc<dyn DbEvents>> {
        self.inner.events.lock().clone()
    }

    /// How the artist page ranks Popular (from Settings).
    pub fn set_popular_source(&self, source: PopularSource) {
        self.inner
            .popular_by_plays
            .store(source == PopularSource::MyPlays, Ordering::Release);
    }

    pub fn popular_source(&self) -> PopularSource {
        if self.inner.popular_by_plays.load(Ordering::Acquire) {
            PopularSource::MyPlays
        } else {
            PopularSource::Global
        }
    }

    /// Whether search lists credited artists (the "Link featured artists"
    /// setting).
    pub fn set_link_featured(&self, on: bool) {
        self.inner.link_featured.store(on, Ordering::Release);
    }

    pub fn link_featured(&self) -> bool {
        self.inner.link_featured.load(Ordering::Acquire)
    }

    /// Search falls back to close spellings when the words as typed find little.
    pub fn set_search_typos(&self, on: bool) {
        self.inner.search_typos.store(on, Ordering::Release);
    }

    pub fn search_typos(&self) -> bool {
        self.inner.search_typos.load(Ordering::Acquire)
    }

    /// How file tags shape lists and play contexts (from Settings).
    pub fn set_tag_view(&self, view: crate::tags::TagView) {
        self.inner.tag_view.store(view.bits(), Ordering::Release);
    }

    pub fn tag_view(&self) -> crate::tags::TagView {
        crate::tags::TagView::from_bits(self.inner.tag_view.load(Ordering::Acquire))
    }

    /// Mark a similar-artists fetch for `id` as running. False when one
    /// already is.
    pub(crate) fn begin_similar_fetch(&self, id: &str) -> bool {
        self.inner.similar_in_flight.lock().insert(id.to_string())
    }

    pub(crate) fn end_similar_fetch(&self, id: &str) {
        self.inner.similar_in_flight.lock().remove(id);
    }

    pub(crate) fn generation(&self) -> u64 {
        self.inner.generation.load(Ordering::Acquire)
    }

    pub(crate) fn bump_generation(&self) {
        self.inner.generation.fetch_add(1, Ordering::AcqRel);
    }

    /// Run `f` on a pooled read-only connection.
    pub fn read<T>(&self, f: impl FnOnce(&Connection) -> AppResult<T>) -> AppResult<T> {
        let conn = match self.inner.readers.lock().pop() {
            Some(c) => c,
            None => schema::open_reader(&self.inner.path)?,
        };
        let out = f(&conn);
        let mut pool = self.inner.readers.lock();
        if pool.len() < READ_POOL_MAX {
            pool.push(conn);
        }
        out
    }

    /// Run `f` on the writer connection.
    pub fn write<T>(&self, f: impl FnOnce(&mut Connection) -> AppResult<T>) -> AppResult<T> {
        let mut conn = self.inner.writer.lock();
        f(&mut conn)
    }

    /// [`read`](Self::read) on the blocking pool, for async callers.
    pub async fn read_async<T, F>(&self, f: F) -> AppResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> AppResult<T> + Send + 'static,
    {
        let db = self.clone();
        tokio::task::spawn_blocking(move || db.read(f))
            .await
            .map_err(|e| AppError::Internal(format!("db task: {e}")))?
    }

    /// [`write`](Self::write) on the blocking pool, for async callers.
    pub async fn write_async<T, F>(&self, f: F) -> AppResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> AppResult<T> + Send + 'static,
    {
        let db = self.clone();
        tokio::task::spawn_blocking(move || db.write(f))
            .await
            .map_err(|e| AppError::Internal(format!("db task: {e}")))?
    }

    /// Current sync status (for the `sync_status` command).
    pub fn sync_status(&self) -> SyncStatus {
        let mut s = self.inner.sync.status();
        if s.last_sync_at.is_none() {
            s.last_sync_at = self
                .read(|c| store::sync_state(c).map(|st| st.and_then(|s| s.last_sync_at)))
                .ok()
                .flatten();
        }
        s
    }

    /// Start a sync on a background tokio task unless one is already running.
    /// Must be called from within a tokio runtime (Tauri commands are).
    /// Returns `false` when a sync was already running.
    pub fn start_sync(&self, full: bool) -> AppResult<bool> {
        let source = self
            .source()
            .ok_or_else(|| AppError::Invalid("no library source configured".into()))?;
        Ok(sync::spawn(self.clone(), source, full))
    }

    /// Whether a sync is running now.
    pub fn sync_running(&self) -> bool {
        self.inner.sync.is_running()
    }

    /// Ask a running sync to stop after the current page.
    pub fn cancel_sync(&self) {
        self.inner.sync.cancel();
    }

    /// Run a sync inline (awaits completion). Used by tests and by callers
    /// that want the outcome.
    pub async fn sync_once(
        &self,
        source: Arc<dyn LibrarySource>,
        full: bool,
    ) -> AppResult<SyncOutcome> {
        sync::run(self.clone(), source, full, Arc::new(AtomicBool::new(false))).await
    }
}
