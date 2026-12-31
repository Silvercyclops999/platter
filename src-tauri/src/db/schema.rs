//! Connection setup and versioned migrations (`PRAGMA user_version`).

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

use crate::error::AppResult;

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Open the single writer connection: WAL, foreign keys, busy timeout.
pub fn open_writer(path: &Path) -> AppResult<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    let _mode: String =
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get(0))?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", true)?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    conn.pragma_update(None, "cache_size", -16_000)?; // ~16 MB
    Ok(conn)
}

/// Open a read-only connection for the read pool.
pub fn open_reader(path: &Path) -> AppResult<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    conn.pragma_update(None, "cache_size", -16_000)?;
    Ok(conn)
}

/// Why [`probe`] couldn't read a database file.
#[derive(Debug)]
pub enum ProbeError {
    /// The file is damaged or isn't a database: safe to set aside.
    Damaged(String),
    /// Locked by another process, no permission, a disk error: the file may
    /// be fine, so it is left alone.
    Unavailable(crate::error::AppError),
}

/// Reads the schema version of the database at `path` (0 when there is no
/// file yet), touching every page of the schema so a damaged file shows.
pub fn probe(path: &Path) -> Result<i64, ProbeError> {
    if !path.exists() {
        return Ok(0);
    }
    let classify = |e: rusqlite::Error| match e.sqlite_error_code() {
        Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase) => ProbeError::Damaged(e.to_string()),
        _ => ProbeError::Unavailable(e.into()),
    };
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .map_err(classify)?;
    conn.busy_timeout(BUSY_TIMEOUT).map_err(classify)?;
    conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0)).map_err(classify)?;
    conn.pragma_query_value(None, "user_version", |r| r.get(0)).map_err(classify)
}

/// Whether an open failed because the file couldn't be reached (rather
/// than because it is damaged): those are never set aside.
pub fn is_unavailable(e: &crate::error::AppError) -> bool {
    use crate::error::AppError;
    match e {
        AppError::Io(_) => true,
        AppError::Internal(m) => {
            let m = m.to_ascii_lowercase();
            ["database is locked", "database table is locked", "unable to open", "readonly", "disk is full", "disk i/o error", "permission denied", "busy"]
                .iter()
                .any(|s| m.contains(s))
        }
        _ => false,
    }
}

/// `PRAGMA quick_check` of a file that failed to open, for the log.
pub fn quick_check(path: &Path) -> String {
    let run = || -> rusqlite::Result<String> {
        let c = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        c.query_row("PRAGMA quick_check(5)", [], |r| r.get(0))
    };
    run().unwrap_or_else(|e| e.to_string())
}

/// Moves a damaged database (and its WAL files) to
/// `<name>.broken-<unix time>`. Returns the new path of the main file.
pub fn quarantine(path: &Path) -> AppResult<std::path::PathBuf> {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "library.sqlite".into());
    let mut to = path.with_file_name(format!("{name}.broken-{ts}"));
    let mut n = 1;
    while to.exists() {
        to = path.with_file_name(format!("{name}.broken-{ts}-{n}"));
        n += 1;
    }
    std::fs::rename(path, &to)?;
    for ext in ["-wal", "-shm"] {
        let side = path.with_file_name(format!("{name}{ext}"));
        if side.exists() {
            let dest = to.with_file_name(format!("{}{ext}", to.file_name().unwrap_or_default().to_string_lossy()));
            if std::fs::rename(&side, &dest).is_err() {
                let _ = std::fs::remove_file(&side);
            }
        }
    }
    Ok(to)
}

/// Apply every migration newer than the stored `user_version`.
pub fn migrate(conn: &mut Connection) -> AppResult<()> {
    let current: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    for (i, sql) in MIGRATIONS.iter().enumerate() {
        let version = i as i64 + 1;
        if version <= current {
            continue;
        }
        let tx = conn.transaction()?;
        tx.execute_batch(&skip_existing_columns(&tx, sql)?)?;
        tx.pragma_update(None, "user_version", version)?;
        tx.commit()?;
        tracing::info!(version, "db migrated");
    }
    Ok(())
}

/// A migration with its one-line `ALTER TABLE t ADD COLUMN c ...` statements
/// left out when the column is already there, so a migration that adds
/// columns can run again (a database moved back to an older version, a
/// test re-running migrations) without "duplicate column name".
fn skip_existing_columns(c: &Connection, sql: &str) -> AppResult<String> {
    let mut out = String::with_capacity(sql.len());
    for line in sql.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        let adds = words.len() >= 6
            && words[0].eq_ignore_ascii_case("ALTER")
            && words[1].eq_ignore_ascii_case("TABLE")
            && words[3].eq_ignore_ascii_case("ADD")
            && words[4].eq_ignore_ascii_case("COLUMN");
        if adds {
            let (table, column) = (words[2], words[5].trim_end_matches(';'));
            let mut st = c.prepare(&format!("SELECT 1 FROM pragma_table_info('{}') WHERE name = ?1", table.replace('\'', "")))?;
            if st.exists([column])? {
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    Ok(out)
}

pub const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

/// A database as an older build left it: migrations up to `version` only.
#[cfg(test)]
pub(crate) fn migrate_to(conn: &mut Connection, version: usize) -> AppResult<()> {
    for (i, sql) in MIGRATIONS[..version].iter().enumerate() {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", i as i64 + 1)?;
        tx.commit()?;
    }
    Ok(())
}

/// The migrations, for tests that find one by what it does.
#[cfg(test)]
pub(crate) const MIGRATIONS_FOR_TESTS: &[&str] = MIGRATIONS;

const MIGRATIONS: &[&str] = &[
    // v1 — library cache, search index, listen log, settings.
    // FTS tables: case- and diacritic-insensitive, prefix indexes for
    // search-as-you-type.
    r#"
CREATE TABLE artists (
    pk              INTEGER PRIMARY KEY,
    id              TEXT NOT NULL UNIQUE,
    title           TEXT NOT NULL,
    sort_title      TEXT NOT NULL,
    thumb           TEXT,
    art             TEXT,
    view_count      INTEGER NOT NULL DEFAULT 0,
    latest_added_at INTEGER NOT NULL DEFAULT 0,
    seen_gen        INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX artists_sort ON artists (sort_title COLLATE NOCASE);
CREATE INDEX artists_plays ON artists (view_count DESC);
CREATE INDEX artists_recent ON artists (latest_added_at DESC);

CREATE TABLE albums (
    pk             INTEGER PRIMARY KEY,
    id             TEXT NOT NULL UNIQUE,
    title          TEXT NOT NULL,
    sort_title     TEXT NOT NULL,
    artist_id      TEXT NOT NULL,
    artist_title   TEXT NOT NULL,
    year           INTEGER,
    thumb          TEXT,
    format         TEXT,
    subformats     TEXT NOT NULL DEFAULT '[]',
    section        TEXT NOT NULL DEFAULT 'albums',
    section_rank   INTEGER NOT NULL DEFAULT 0,
    genres         TEXT NOT NULL DEFAULT '[]',
    track_count    INTEGER NOT NULL DEFAULT 0,
    added_at       INTEGER NOT NULL DEFAULT 0,
    view_count     INTEGER NOT NULL DEFAULT 0,
    last_viewed_at INTEGER,
    tint           TEXT,
    seen_gen       INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX albums_sort ON albums (sort_title COLLATE NOCASE);
CREATE INDEX albums_artist_sort ON albums (artist_title COLLATE NOCASE, year, sort_title COLLATE NOCASE);
CREATE INDEX albums_artist ON albums (artist_id, section_rank, year DESC);
CREATE INDEX albums_year ON albums (year DESC);
CREATE INDEX albums_added ON albums (added_at DESC);
CREATE INDEX albums_plays ON albums (view_count DESC);
CREATE INDEX albums_section ON albums (section, sort_title COLLATE NOCASE);

CREATE TABLE tracks (
    pk             INTEGER PRIMARY KEY,
    id             TEXT NOT NULL UNIQUE,
    title          TEXT NOT NULL,
    album_id       TEXT NOT NULL,
    album_title    TEXT NOT NULL,
    artist_id      TEXT NOT NULL,
    artist_title   TEXT NOT NULL,
    track_artist   TEXT,
    track_number   INTEGER NOT NULL DEFAULT 0,
    disc_number    INTEGER NOT NULL DEFAULT 1,
    duration_ms    INTEGER NOT NULL DEFAULT 0,
    thumb          TEXT,
    part_key       TEXT NOT NULL,
    codec          TEXT,
    container      TEXT,
    bitrate        INTEGER,
    bit_depth      INTEGER,
    sample_rate    INTEGER,
    user_rating    REAL,
    view_count     INTEGER NOT NULL DEFAULT 0,
    last_viewed_at INTEGER,
    seen_gen       INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX tracks_album ON tracks (album_id, disc_number, track_number);
CREATE INDEX tracks_artist_plays ON tracks (artist_id, view_count DESC);

CREATE TABLE playlists (
    pk          INTEGER PRIMARY KEY,
    id          TEXT NOT NULL UNIQUE,
    title       TEXT NOT NULL,
    smart       INTEGER NOT NULL DEFAULT 0,
    track_count INTEGER NOT NULL DEFAULT 0,
    duration_ms INTEGER NOT NULL DEFAULT 0,
    thumb       TEXT,
    seen_gen    INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE playlist_items (
    playlist_id TEXT NOT NULL REFERENCES playlists (id) ON DELETE CASCADE,
    position    INTEGER NOT NULL,
    track_id    TEXT NOT NULL,
    PRIMARY KEY (playlist_id, position)
) WITHOUT ROWID;

-- Plex play history (/status/sessions/history/all): feeds Home.
CREATE TABLE play_history (
    rating_key TEXT NOT NULL,
    viewed_at  INTEGER NOT NULL,
    PRIMARY KEY (rating_key, viewed_at)
) WITHOUT ROWID;
CREATE INDEX play_history_at ON play_history (viewed_at DESC);

CREATE TABLE sync_state (
    id                INTEGER PRIMARY KEY CHECK (id = 1),
    section_id        TEXT NOT NULL,
    section_uuid      TEXT NOT NULL,
    section_title     TEXT,
    last_sync_at      INTEGER,
    last_full_sync_at INTEGER,
    generation        INTEGER NOT NULL DEFAULT 0
);

-- Spec 06 local listen log. Times are unix ms.
CREATE TABLE listen_log (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    rating_key        TEXT NOT NULL,
    part_key          TEXT,
    started_at        INTEGER NOT NULL,
    ended_at          INTEGER,
    duration_ms       INTEGER NOT NULL DEFAULT 0,
    ms_listened       INTEGER NOT NULL DEFAULT 0,
    completed         INTEGER NOT NULL DEFAULT 0,
    skipped           INTEGER NOT NULL DEFAULT 0,
    skipped_at_ms     INTEGER,
    context_kind      TEXT,
    context_id        TEXT,
    device            TEXT,
    offline           INTEGER NOT NULL DEFAULT 0,
    scrobbled         INTEGER NOT NULL DEFAULT 0,
    reported_to_plex  INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX listen_log_started ON listen_log (started_at DESC);
CREATE INDEX listen_log_key ON listen_log (rating_key);

-- Timeline / scrobble calls waiting to be sent (offline replay), in order.
CREATE TABLE report_queue (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    play_id     INTEGER REFERENCES listen_log (id) ON DELETE SET NULL,
    kind        TEXT NOT NULL,
    rating_key  TEXT NOT NULL,
    state       TEXT,
    time_ms     INTEGER,
    duration_ms INTEGER,
    at          INTEGER NOT NULL,
    sent_at     INTEGER
);
CREATE INDEX report_queue_pending ON report_queue (sent_at, at, id);

CREATE TABLE recent_searches (
    query      TEXT PRIMARY KEY,
    norm       TEXT NOT NULL UNIQUE,
    searched_at INTEGER NOT NULL
);

CREATE TABLE kv (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

-- Search index: external-content FTS5 tables kept in step by triggers.
CREATE VIRTUAL TABLE artists_fts USING fts5 (title, content = 'artists', content_rowid = 'pk', tokenize = "unicode61 remove_diacritics 2", prefix = '1 2 3');
CREATE VIRTUAL TABLE albums_fts USING fts5 (title, artist_title, content = 'albums', content_rowid = 'pk', tokenize = "unicode61 remove_diacritics 2", prefix = '1 2 3');
CREATE VIRTUAL TABLE tracks_fts USING fts5 (title, artist_title, album_title, track_artist, content = 'tracks', content_rowid = 'pk', tokenize = "unicode61 remove_diacritics 2", prefix = '1 2 3');
CREATE VIRTUAL TABLE playlists_fts USING fts5 (title, content = 'playlists', content_rowid = 'pk', tokenize = "unicode61 remove_diacritics 2", prefix = '1 2 3');

CREATE VIRTUAL TABLE artists_vocab USING fts5vocab (artists_fts, row);
CREATE VIRTUAL TABLE albums_vocab USING fts5vocab (albums_fts, row);
CREATE VIRTUAL TABLE tracks_vocab USING fts5vocab (tracks_fts, row);
CREATE VIRTUAL TABLE playlists_vocab USING fts5vocab (playlists_fts, row);

CREATE TRIGGER artists_ai AFTER INSERT ON artists BEGIN
    INSERT INTO artists_fts (rowid, title) VALUES (new.pk, new.title);
END;
CREATE TRIGGER artists_ad AFTER DELETE ON artists BEGIN
    INSERT INTO artists_fts (artists_fts, rowid, title) VALUES ('delete', old.pk, old.title);
END;
CREATE TRIGGER artists_au AFTER UPDATE OF title ON artists
    WHEN old.title IS NOT new.title BEGIN
    INSERT INTO artists_fts (artists_fts, rowid, title) VALUES ('delete', old.pk, old.title);
    INSERT INTO artists_fts (rowid, title) VALUES (new.pk, new.title);
END;

CREATE TRIGGER albums_ai AFTER INSERT ON albums BEGIN
    INSERT INTO albums_fts (rowid, title, artist_title) VALUES (new.pk, new.title, new.artist_title);
END;
CREATE TRIGGER albums_ad AFTER DELETE ON albums BEGIN
    INSERT INTO albums_fts (albums_fts, rowid, title, artist_title) VALUES ('delete', old.pk, old.title, old.artist_title);
END;
CREATE TRIGGER albums_au AFTER UPDATE OF title, artist_title ON albums
    WHEN old.title IS NOT new.title OR old.artist_title IS NOT new.artist_title BEGIN
    INSERT INTO albums_fts (albums_fts, rowid, title, artist_title) VALUES ('delete', old.pk, old.title, old.artist_title);
    INSERT INTO albums_fts (rowid, title, artist_title) VALUES (new.pk, new.title, new.artist_title);
END;

CREATE TRIGGER tracks_ai AFTER INSERT ON tracks BEGIN
    INSERT INTO tracks_fts (rowid, title, artist_title, album_title, track_artist)
    VALUES (new.pk, new.title, new.artist_title, new.album_title, new.track_artist);
END;
CREATE TRIGGER tracks_ad AFTER DELETE ON tracks BEGIN
    INSERT INTO tracks_fts (tracks_fts, rowid, title, artist_title, album_title, track_artist)
    VALUES ('delete', old.pk, old.title, old.artist_title, old.album_title, old.track_artist);
END;
CREATE TRIGGER tracks_au AFTER UPDATE OF title, artist_title, album_title, track_artist ON tracks
    WHEN old.title IS NOT new.title OR old.artist_title IS NOT new.artist_title
      OR old.album_title IS NOT new.album_title OR old.track_artist IS NOT new.track_artist BEGIN
    INSERT INTO tracks_fts (tracks_fts, rowid, title, artist_title, album_title, track_artist)
    VALUES ('delete', old.pk, old.title, old.artist_title, old.album_title, old.track_artist);
    INSERT INTO tracks_fts (rowid, title, artist_title, album_title, track_artist)
    VALUES (new.pk, new.title, new.artist_title, new.album_title, new.track_artist);
END;

CREATE TRIGGER playlists_ai AFTER INSERT ON playlists BEGIN
    INSERT INTO playlists_fts (rowid, title) VALUES (new.pk, new.title);
END;
CREATE TRIGGER playlists_ad AFTER DELETE ON playlists BEGIN
    INSERT INTO playlists_fts (playlists_fts, rowid, title) VALUES ('delete', old.pk, old.title);
END;
CREATE TRIGGER playlists_au AFTER UPDATE OF title ON playlists
    WHEN old.title IS NOT new.title BEGIN
    INSERT INTO playlists_fts (playlists_fts, rowid, title) VALUES ('delete', old.pk, old.title);
    INSERT INTO playlists_fts (rowid, title) VALUES (new.pk, new.title);
END;
"#,
    // v2: global listener count per track (Plex `ratingCount`). Existing rows
    // have none yet, so the next sync runs as a full pass to fill it.
    r#"
ALTER TABLE tracks ADD COLUMN rating_count INTEGER;
UPDATE sync_state SET last_full_sync_at = NULL;
"#,
    // v3: artist biography (Plex `summary`, on list items; the next sync runs
    // as a full pass to fill it) and similar artists (Plex `Similar`, only in
    // artist detail, fetched when an artist page opens; see db::similar).
    r#"
ALTER TABLE artists ADD COLUMN summary TEXT;
ALTER TABLE artists ADD COLUMN similar TEXT NOT NULL DEFAULT '[]';
ALTER TABLE artists ADD COLUMN similar_fetched_at INTEGER;
UPDATE sync_state SET last_full_sync_at = NULL;
"#,
    // v4: recent searches are the items opened from search (artist, album,
    // track or playlist), not query text.
    r#"
DROP TABLE recent_searches;
CREATE TABLE search_recents (
    kind      TEXT NOT NULL,
    id        TEXT NOT NULL,
    opened_at INTEGER NOT NULL,
    PRIMARY KEY (kind, id)
);
"#,
    // v5: playlist editing. Playlists keep their description and Plex
    // updatedAt; items keep Plex's playlistItemID (needed to remove or move
    // one). Playlists made here start local only until their first song
    // reaches Plex. Edits queue in playlist_ops and replay in order; an id
    // made here maps to the Plex id once created (playlist_aliases).
    // duration_ms = -1 makes the next sync refetch every playlist's items so
    // the item ids fill in.
    r#"
ALTER TABLE playlists ADD COLUMN summary TEXT;
ALTER TABLE playlists ADD COLUMN updated_at INTEGER;
ALTER TABLE playlists ADD COLUMN local_only INTEGER NOT NULL DEFAULT 0;
ALTER TABLE playlist_items ADD COLUMN item_id TEXT;
UPDATE playlist_items SET item_id = 'local:' || playlist_id || '.' || position;
UPDATE playlists SET duration_ms = -1;
CREATE TABLE playlist_ops (
    seq         INTEGER PRIMARY KEY AUTOINCREMENT,
    playlist_id TEXT NOT NULL,
    op          TEXT NOT NULL,
    attempts    INTEGER NOT NULL DEFAULT 0,
    created_at  INTEGER NOT NULL
);
CREATE INDEX playlist_ops_playlist ON playlist_ops (playlist_id);
CREATE TABLE playlist_aliases (
    local_id TEXT PRIMARY KEY,
    plex_id  TEXT NOT NULL
) WITHOUT ROWID;
"#,
    // v6: artist info from outside sources (artistinfo::cache). One row per
    // artist and source; data is the source's JSON, NULL when it had nothing.
    r#"
CREATE TABLE artist_info (
    artist_id  TEXT NOT NULL,
    source     TEXT NOT NULL,
    data       TEXT,
    fetched_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY (artist_id, source)
) WITHOUT ROWID;
"#,
    // v7: likes. Tracks keep when they were rated (Plex lastRatedAt: the
    // Liked Songs "date added") and their own genre and mood tags (its
    // filter chips); the next sync runs as a full pass to fill both. Rating
    // writes queue in rating_ops, one per track, until Plex has them; each
    // keeps the rating it replaced so a refused write can be rolled back.
    r#"
ALTER TABLE tracks ADD COLUMN rated_at INTEGER;
ALTER TABLE tracks ADD COLUMN genres TEXT NOT NULL DEFAULT '[]';
CREATE INDEX tracks_rated ON tracks (rated_at DESC) WHERE user_rating IS NOT NULL;
CREATE TABLE rating_ops (
    seq           INTEGER PRIMARY KEY AUTOINCREMENT,
    track_id      TEXT NOT NULL UNIQUE,
    rating        REAL,
    prev_rating   REAL,
    prev_rated_at INTEGER,
    attempts      INTEGER NOT NULL DEFAULT 0,
    created_at    INTEGER NOT NULL
);
UPDATE sync_state SET last_full_sync_at = NULL;
"#,
    // v8: loudness and silence per track (db::trackaudio). Plex's gain,
    // albumGain, peak and albumPeak come from track detail on first play
    // (loudness_at marks the fetch, even when Plex had none); the quiet
    // lead-in and run-out are measured while a track decodes, for smart
    // crossfades. Sync never touches these columns.
    r#"
ALTER TABLE tracks ADD COLUMN gain_db REAL;
ALTER TABLE tracks ADD COLUMN album_gain_db REAL;
ALTER TABLE tracks ADD COLUMN peak REAL;
ALTER TABLE tracks ADD COLUMN album_peak REAL;
ALTER TABLE tracks ADD COLUMN loudness_at INTEGER;
ALTER TABLE tracks ADD COLUMN head_silence_ms INTEGER;
ALTER TABLE tracks ADD COLUMN tail_silence_ms INTEGER;
"#,
    // v9: public share links found for songs and albums (share::cache). One
    // row per lookup, keyed by the folded search fields; url NULL = no match.
    r#"
CREATE TABLE share_links (
    key        TEXT PRIMARY KEY,
    url        TEXT,
    fetched_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
);
"#,
    // v10: public cover URLs for Discord status, per album
    // (platform::discord::art). source is "caa" (url NULL: Cover Art Archive
    // has none) or "imgur" (kept for good).
    r#"
CREATE TABLE IF NOT EXISTS discord_art (
    album_id   TEXT PRIMARY KEY,
    url        TEXT,
    source     TEXT NOT NULL,
    fetched_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
);
"#,
    // v11: artist names that contain a separator ("Tyler, The Maker"),
    // learned from ListenBrainz artist credits (db::popular), so splitting a
    // track's artist line keeps them whole. key is the lower-cased name.
    r#"
CREATE TABLE IF NOT EXISTS credit_names (
    key  TEXT PRIMARY KEY,
    name TEXT NOT NULL
) WITHOUT ROWID;
"#,
    // v12: LRCLIB lyrics (lyrics::cache). One row per lookup, keyed by the
    // folded artist, title, album and duration; body NULL = none found.
    r#"
CREATE TABLE IF NOT EXISTS lyrics_cache (
    key        TEXT PRIMARY KEY,
    body       TEXT,
    matched    INTEGER NOT NULL DEFAULT 0,
    fetched_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
);
"#,
    // v13: tags read from the files themselves (tags::). One row per media
    // part key; the key carries the part's update stamp, so a changed file
    // gets a new key and is read again. status: ok, failed (read error, tried
    // again when the file changes) or skipped (no Range support and too big).
    // album_tags is derived from file_tags after each scan batch.
    r#"
CREATE TABLE IF NOT EXISTS file_tags (
    part_key   TEXT PRIMARY KEY,
    status     TEXT NOT NULL,
    explicit   INTEGER,
    version    TEXT,
    era        TEXT,
    quality    TEXT,
    date       TEXT,
    edition    TEXT,
    grp        TEXT,
    source     TEXT,
    flags      TEXT,
    scanned_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS tracks_part_key ON tracks (part_key);
CREATE TABLE IF NOT EXISTS album_tags (
    album_id TEXT PRIMARY KEY,
    explicit INTEGER NOT NULL DEFAULT 0,
    version  TEXT,
    edition  TEXT,
    grp      TEXT,
    flagged  INTEGER NOT NULL DEFAULT 0,
    face_id  TEXT
);
CREATE INDEX IF NOT EXISTS album_tags_grp ON album_tags (grp);
"#,
    // v14: lyrics the user wrote in the app (lyrics::user), as LRC text (or
    // plain lines), one row per track. prefer: show them ahead of Plex's.
    r#"
CREATE TABLE IF NOT EXISTS user_lyrics (
    track_id   TEXT PRIMARY KEY,
    body       TEXT NOT NULL,
    prefer     INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL
);
"#,
    // v15: lyrics transcribed on this computer (lyrics::transcribe) go into
    // user_lyrics with auto set to the model's name, so the editor opens them;
    // saving in the editor clears it. lyrics_auto_empty remembers songs that
    // were transcribed and had no words, so the batch doesn't redo them.
    r#"
ALTER TABLE user_lyrics ADD COLUMN auto TEXT;
CREATE TABLE IF NOT EXISTS lyrics_auto_empty (
    track_id   TEXT PRIMARY KEY,
    model      TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
"#,
    // v16: album release date (Plex originallyAvailableAt) and label (studio)
    // for the album page footer. Both are on list items; the next sync runs as
    // a full pass to fill them.
    r#"
ALTER TABLE albums ADD COLUMN released TEXT;
ALTER TABLE albums ADD COLUMN studio TEXT;
UPDATE sync_state SET last_full_sync_at = NULL;
"#,
    // v17: downloads (downloads::store). download_items are what the user
    // turned on (album, playlist, liked, mix), with their songs in
    // download_item_tracks; download_files has one row per song file, shared
    // by every item that holds the song. state: queued, done, failed or
    // missing (gone from disk). seq is the queue order.
    r#"
CREATE TABLE IF NOT EXISTS download_items (
    kind     TEXT NOT NULL,
    id       TEXT NOT NULL,
    title    TEXT NOT NULL DEFAULT '',
    added_at INTEGER NOT NULL,
    PRIMARY KEY (kind, id)
);
CREATE TABLE IF NOT EXISTS download_item_tracks (
    kind     TEXT NOT NULL,
    id       TEXT NOT NULL,
    track_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    PRIMARY KEY (kind, id, track_id)
);
CREATE INDEX IF NOT EXISTS download_item_tracks_track ON download_item_tracks (track_id);
CREATE TABLE IF NOT EXISTS download_files (
    track_id    TEXT PRIMARY KEY,
    seq         INTEGER NOT NULL,
    state       TEXT NOT NULL,
    part_key    TEXT NOT NULL DEFAULT '',
    quality     TEXT NOT NULL DEFAULT 'original',
    file        TEXT,
    size        INTEGER NOT NULL DEFAULT 0,
    error       TEXT,
    attempts    INTEGER NOT NULL DEFAULT 0,
    next_try_at INTEGER NOT NULL DEFAULT 0,
    done_at     INTEGER
);
CREATE INDEX IF NOT EXISTS download_files_queue ON download_files (state, seq);
"#,
    // v18: made-for-you mixes (mixes::). Albums keep their Plex style and
    // mood tags (collected per tag value, like format); the next sync runs as
    // a full pass to fill them. Generated mixes are cached with their songs
    // in order; `day` is the local day they were made for (after 4 am).
    r#"
ALTER TABLE albums ADD COLUMN styles TEXT NOT NULL DEFAULT '[]';
ALTER TABLE albums ADD COLUMN moods TEXT NOT NULL DEFAULT '[]';
CREATE TABLE IF NOT EXISTS mixes (
    id           TEXT PRIMARY KEY,
    kind         TEXT NOT NULL,
    position     INTEGER NOT NULL,
    title        TEXT NOT NULL,
    description  TEXT NOT NULL,
    color        TEXT NOT NULL,
    artist_ids   TEXT NOT NULL DEFAULT '[]',
    tag          TEXT,
    day          TEXT NOT NULL,
    generated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS mix_tracks (
    mix_id   TEXT NOT NULL REFERENCES mixes (id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    track_id TEXT NOT NULL,
    familiar INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (mix_id, position)
) WITHOUT ROWID;
UPDATE sync_state SET last_full_sync_at = NULL;
"#,
    // v19: app-only state that can travel in the sync file (sync::). One row
    // per entry: a namespace (pins, folders, ...), a key, the value as JSON
    // (NULL for a deletion, kept as a tombstone), when it changed (ms) and on
    // which device. Last writer wins per entry.
    r#"
CREATE TABLE IF NOT EXISTS sync_entries (
    ns     TEXT NOT NULL,
    key    TEXT NOT NULL,
    value  TEXT,
    ts     INTEGER NOT NULL,
    device TEXT NOT NULL,
    PRIMARY KEY (ns, key)
) WITHOUT ROWID;
"#,
    // v20: whether Plex matched each album (guid plex://... = 1, local://... =
    // 0, NULL until the next sync fills it). Feeds the unreleased guess.
    r#"
ALTER TABLE albums ADD COLUMN matched INTEGER;
UPDATE sync_state SET last_full_sync_at = NULL;
"#,
    // v21: server-qualified ids (crate::sid). Every Plex id and server image
    // path in the cache gets its server's tag. That needs the server's
    // machine id, so this only marks the rewrite as owed; db::qualify does
    // it in place once the server is known and keeps that tag as the one
    // older plain ids map to.
    r#"
INSERT OR REPLACE INTO kv (key, value) VALUES ('ids.pending', '1');
"#,
    // v22: more than one library. `src` names the library a row was read
    // from ('' for the connected server's main library, which every row
    // before this came from; `<server tag>/<section id>` for the others), so
    // each library's sync only adds and removes its own rows. `mbid` holds
    // the MusicBrainz id Plex matched, and `dupes` the albums, songs and
    // artists that are the same as one on another server (db::merge).
    r#"
ALTER TABLE artists ADD COLUMN src TEXT NOT NULL DEFAULT '';
ALTER TABLE albums ADD COLUMN src TEXT NOT NULL DEFAULT '';
ALTER TABLE tracks ADD COLUMN src TEXT NOT NULL DEFAULT '';
ALTER TABLE albums ADD COLUMN mbid TEXT;
ALTER TABLE tracks ADD COLUMN mbid TEXT;
CREATE INDEX IF NOT EXISTS artists_src ON artists (src);
CREATE INDEX IF NOT EXISTS albums_src ON albums (src);
CREATE INDEX IF NOT EXISTS tracks_src ON tracks (src);
CREATE TABLE IF NOT EXISTS dupes (
    id    TEXT PRIMARY KEY,
    kind  TEXT NOT NULL,
    canon TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS dupes_canon ON dupes (canon);
"#,
    // v23: what MusicBrainz said about albums Plex couldn't match
    // (artistinfo::releasecheck). found = 1 with the release group and
    // release ids, 0 when nothing matched. Checked again after expires_at.
    r#"
CREATE TABLE IF NOT EXISTS album_mb_check (
    album_id         TEXT PRIMARY KEY,
    found            INTEGER NOT NULL,
    release_group_id TEXT,
    release_id       TEXT,
    checked_at       INTEGER NOT NULL,
    expires_at       INTEGER NOT NULL
) WITHOUT ROWID;
"#,
    // v24: Discord covers go to more than one upload host, some of which
    // delete files after hours or days (platform::discord::hosts). `host`
    // names the upload host and `link_expires_at` is when it deletes the
    // file (NULL: kept). Earlier Imgur and catbox.moe links are kept.
    r#"
ALTER TABLE discord_art ADD COLUMN host TEXT;
ALTER TABLE discord_art ADD COLUMN link_expires_at INTEGER;
UPDATE discord_art SET host = source WHERE source IN ('imgur', 'catbox');
"#,
    // v25: what a play was at the time it was played, so history and stats
    // still read after a song leaves the library (db::listens). Older rows
    // are filled from the track cache in the background where the rating
    // key still resolves. `duration_ms` already holds the play-time length.
    // imported_plays holds plays brought in from elsewhere (Plex history,
    // Tautulli, a file), one row per source play.
    r#"
ALTER TABLE listen_log ADD COLUMN snap_title TEXT;
ALTER TABLE listen_log ADD COLUMN snap_artist TEXT;
ALTER TABLE listen_log ADD COLUMN snap_album TEXT;
ALTER TABLE listen_log ADD COLUMN snap_album_artist TEXT;
CREATE INDEX IF NOT EXISTS listen_log_unsnapped ON listen_log (id) WHERE snap_title IS NULL;
CREATE TABLE IF NOT EXISTS imported_plays (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    source      TEXT NOT NULL,
    source_id   TEXT NOT NULL,
    played_at   INTEGER NOT NULL,
    ms_played   INTEGER,
    title       TEXT NOT NULL,
    artist      TEXT,
    album       TEXT,
    rating_key  TEXT,
    matched_at  INTEGER,
    UNIQUE (source, source_id)
);
CREATE INDEX IF NOT EXISTS imported_plays_at ON imported_plays (played_at);
CREATE INDEX IF NOT EXISTS imported_plays_key ON imported_plays (rating_key);
"#,
    // v26: song identity (identity::). file_tags keeps the ISRC and the
    // MusicBrainz recording id, and `ver` is the tag cache version a row was
    // read with (0 before this): rows older than tags::CACHE_VERSION are read
    // again. song_index holds every synced song under its folded artist and
    // title, one row per artist name it goes by (album artist, and the
    // song's own artist when it differs), for finding the same song on any
    // server.
    r#"
ALTER TABLE file_tags ADD COLUMN isrc TEXT;
ALTER TABLE file_tags ADD COLUMN recording_mbid TEXT;
ALTER TABLE file_tags ADD COLUMN ver INTEGER NOT NULL DEFAULT 0;
CREATE TABLE IF NOT EXISTS song_index (
    track_id       TEXT NOT NULL,
    artist_fold    TEXT NOT NULL,
    title_fold     TEXT NOT NULL,
    version_fold   TEXT NOT NULL DEFAULT '',
    album_fold     TEXT NOT NULL DEFAULT '',
    artist_id      TEXT NOT NULL,
    duration_ms    INTEGER NOT NULL DEFAULT 0,
    isrc           TEXT,
    recording_mbid TEXT,
    plex_mbid      TEXT,
    unreleased     INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (track_id, artist_fold)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS song_index_key ON song_index (artist_fold, title_fold);
CREATE INDEX IF NOT EXISTS song_index_artist ON song_index (artist_id);
CREATE INDEX IF NOT EXISTS song_index_isrc ON song_index (isrc) WHERE isrc IS NOT NULL;
CREATE INDEX IF NOT EXISTS song_index_rec ON song_index (recording_mbid) WHERE recording_mbid IS NOT NULL;
CREATE INDEX IF NOT EXISTS song_index_mbid ON song_index (plex_mbid) WHERE plex_mbid IS NOT NULL;
"#,
    // v27: library import (import::). One row per source the user imported
    // from, the songs its files named (each matched once: matched, unsure
    // or missing, plus the review decision), its playlists and their
    // songs in order, its liked songs and its saved albums. Plays go to
    // imported_plays.
    r#"
CREATE TABLE IF NOT EXISTS import_sources (
    source      TEXT PRIMARY KEY,
    imported_at INTEGER NOT NULL,
    file_name   TEXT,
    stats       TEXT NOT NULL DEFAULT '{}'
);
CREATE TABLE IF NOT EXISTS import_songs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    source      TEXT NOT NULL,
    song_key    TEXT NOT NULL,
    artist      TEXT NOT NULL,
    title       TEXT NOT NULL,
    album       TEXT,
    duration_ms INTEGER,
    isrc        TEXT,
    service_id  TEXT,
    artist_fold TEXT NOT NULL,
    title_fold  TEXT NOT NULL,
    status      TEXT NOT NULL DEFAULT 'missing',
    track_id    TEXT,
    tier        TEXT,
    confidence  INTEGER NOT NULL DEFAULT 0,
    candidates  TEXT NOT NULL DEFAULT '[]',
    reviewed    INTEGER NOT NULL DEFAULT 0,
    matched_at  INTEGER,
    UNIQUE (source, song_key)
);
CREATE INDEX IF NOT EXISTS import_songs_status ON import_songs (status);
CREATE INDEX IF NOT EXISTS import_songs_name ON import_songs (artist_fold, title_fold);
CREATE TABLE IF NOT EXISTS import_playlists (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    source      TEXT NOT NULL,
    name        TEXT NOT NULL,
    name_key    TEXT NOT NULL,
    imported_at INTEGER NOT NULL,
    UNIQUE (source, name_key)
);
CREATE TABLE IF NOT EXISTS import_playlist_items (
    playlist_id INTEGER NOT NULL REFERENCES import_playlists (id) ON DELETE CASCADE,
    position    INTEGER NOT NULL,
    song_id     INTEGER NOT NULL REFERENCES import_songs (id) ON DELETE CASCADE,
    PRIMARY KEY (playlist_id, position)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS import_playlist_items_song ON import_playlist_items (song_id);
CREATE TABLE IF NOT EXISTS import_likes (
    source   TEXT NOT NULL,
    song_id  INTEGER NOT NULL REFERENCES import_songs (id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    PRIMARY KEY (source, song_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS import_likes_song ON import_likes (song_id);
CREATE TABLE IF NOT EXISTS import_albums (
    source      TEXT NOT NULL,
    artist_fold TEXT NOT NULL,
    album_fold  TEXT NOT NULL,
    artist      TEXT NOT NULL,
    album       TEXT NOT NULL,
    found       INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (source, artist_fold, album_fold)
) WITHOUT ROWID;
"#,
    // v28: listening stats (stats::). Plays summed per local day (days since
    // 1970-01-01 in local time) for each song, artist, album and genre, and
    // per day and hour for totals. stats_song, stats_artist and stats_album
    // hold each item's names and its all-time totals. Triggers mark the day
    // of every play that's added, changed or removed in stats_dirty, and
    // stats::refresh recounts only those days. Every day with plays starts
    // dirty, so the first refresh counts the whole history once.
    r#"
CREATE TABLE IF NOT EXISTS stats_dirty (day INTEGER PRIMARY KEY);
CREATE TABLE IF NOT EXISTS stats_hour (
    day   INTEGER NOT NULL,
    hour  INTEGER NOT NULL,
    plays INTEGER NOT NULL,
    ms    INTEGER NOT NULL,
    PRIMARY KEY (day, hour)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS stats_song_day (
    day      INTEGER NOT NULL,
    song_key TEXT NOT NULL,
    plays    INTEGER NOT NULL,
    ms       INTEGER NOT NULL,
    first_at INTEGER NOT NULL,
    last_at  INTEGER NOT NULL,
    PRIMARY KEY (day, song_key)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS stats_song_day_key ON stats_song_day (song_key, day, plays);
CREATE TABLE IF NOT EXISTS stats_artist_day (
    day        INTEGER NOT NULL,
    artist_key TEXT NOT NULL,
    plays      INTEGER NOT NULL,
    ms         INTEGER NOT NULL,
    PRIMARY KEY (day, artist_key)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS stats_artist_day_key ON stats_artist_day (artist_key, day, plays);
CREATE TABLE IF NOT EXISTS stats_album_day (
    day       INTEGER NOT NULL,
    album_key TEXT NOT NULL,
    plays     INTEGER NOT NULL,
    ms        INTEGER NOT NULL,
    PRIMARY KEY (day, album_key)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS stats_album_day_key ON stats_album_day (album_key, day, plays);
CREATE TABLE IF NOT EXISTS stats_genre_day (
    day   INTEGER NOT NULL,
    genre TEXT NOT NULL,
    plays INTEGER NOT NULL,
    ms    INTEGER NOT NULL,
    PRIMARY KEY (day, genre)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS stats_song (
    song_key   TEXT PRIMARY KEY,
    rating_key TEXT,
    title      TEXT NOT NULL,
    artist     TEXT NOT NULL,
    album      TEXT,
    artist_key TEXT NOT NULL,
    album_key  TEXT,
    seen_at    INTEGER NOT NULL,
    plays      INTEGER NOT NULL DEFAULT 0,
    ms         INTEGER NOT NULL DEFAULT 0,
    first_at   INTEGER,
    last_at    INTEGER
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS stats_song_rank ON stats_song (plays DESC, ms DESC);
CREATE INDEX IF NOT EXISTS stats_song_artist ON stats_song (artist_key, first_at);
CREATE INDEX IF NOT EXISTS stats_song_album ON stats_song (album_key, first_at);
CREATE TABLE IF NOT EXISTS stats_artist (
    artist_key TEXT PRIMARY KEY,
    name       TEXT NOT NULL,
    artist_id  TEXT,
    seen_at    INTEGER NOT NULL,
    plays      INTEGER NOT NULL DEFAULT 0,
    ms         INTEGER NOT NULL DEFAULT 0,
    first_at   INTEGER,
    last_at    INTEGER
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS stats_artist_rank ON stats_artist (plays DESC, ms DESC);
CREATE TABLE IF NOT EXISTS stats_album (
    album_key TEXT PRIMARY KEY,
    title     TEXT NOT NULL,
    artist    TEXT NOT NULL,
    album_id  TEXT,
    seen_at   INTEGER NOT NULL,
    plays     INTEGER NOT NULL DEFAULT 0,
    ms        INTEGER NOT NULL DEFAULT 0,
    first_at  INTEGER,
    last_at   INTEGER
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS stats_album_rank ON stats_album (plays DESC, ms DESC);
CREATE INDEX IF NOT EXISTS stats_album_id ON stats_album (album_id) WHERE album_id IS NOT NULL;

CREATE TRIGGER IF NOT EXISTS stats_listen_ins AFTER INSERT ON listen_log BEGIN
    INSERT OR IGNORE INTO stats_dirty VALUES
        (CAST(julianday(date(NEW.started_at / 1000, 'unixepoch', 'localtime')) - 2440587.5 AS INTEGER));
END;
CREATE TRIGGER IF NOT EXISTS stats_listen_upd AFTER UPDATE OF
    rating_key, started_at, ended_at, duration_ms, ms_listened, skipped,
    snap_title, snap_artist, snap_album, snap_album_artist ON listen_log BEGIN
    INSERT OR IGNORE INTO stats_dirty VALUES
        (CAST(julianday(date(OLD.started_at / 1000, 'unixepoch', 'localtime')) - 2440587.5 AS INTEGER)),
        (CAST(julianday(date(NEW.started_at / 1000, 'unixepoch', 'localtime')) - 2440587.5 AS INTEGER));
END;
CREATE TRIGGER IF NOT EXISTS stats_listen_del AFTER DELETE ON listen_log BEGIN
    INSERT OR IGNORE INTO stats_dirty VALUES
        (CAST(julianday(date(OLD.started_at / 1000, 'unixepoch', 'localtime')) - 2440587.5 AS INTEGER));
END;
CREATE TRIGGER IF NOT EXISTS stats_import_ins AFTER INSERT ON imported_plays BEGIN
    INSERT OR IGNORE INTO stats_dirty VALUES
        (CAST(julianday(date(NEW.played_at / 1000, 'unixepoch', 'localtime')) - 2440587.5 AS INTEGER));
END;
CREATE TRIGGER IF NOT EXISTS stats_import_upd AFTER UPDATE OF
    played_at, ms_played, title, artist, album, rating_key ON imported_plays BEGIN
    INSERT OR IGNORE INTO stats_dirty VALUES
        (CAST(julianday(date(OLD.played_at / 1000, 'unixepoch', 'localtime')) - 2440587.5 AS INTEGER)),
        (CAST(julianday(date(NEW.played_at / 1000, 'unixepoch', 'localtime')) - 2440587.5 AS INTEGER));
END;
CREATE TRIGGER IF NOT EXISTS stats_import_del AFTER DELETE ON imported_plays BEGIN
    INSERT OR IGNORE INTO stats_dirty VALUES
        (CAST(julianday(date(OLD.played_at / 1000, 'unixepoch', 'localtime')) - 2440587.5 AS INTEGER));
END;
INSERT OR IGNORE INTO stats_dirty
    SELECT DISTINCT CAST(julianday(date(started_at / 1000, 'unixepoch', 'localtime')) - 2440587.5 AS INTEGER) FROM listen_log;
INSERT OR IGNORE INTO stats_dirty
    SELECT DISTINCT CAST(julianday(date(played_at / 1000, 'unixepoch', 'localtime')) - 2440587.5 AS INTEGER) FROM imported_plays;
"#,
    // v29: the archive (archive::). Tracks keep their file's path on the
    // server (folder name hints; the next sync runs as a full pass to fill
    // it). album_status holds each album's release status with the evidence
    // behind it (JSON) and its weight. versions puts every song in a group
    // with its other versions (group_key), with the song's own release
    // status and, for a probable alternate, the released song it's like.
    // Both are rebuilt after syncs, tag scans and marks.
    r#"
ALTER TABLE tracks ADD COLUMN file TEXT;
CREATE TABLE IF NOT EXISTS album_status (
    album_id  TEXT PRIMARY KEY,
    artist_id TEXT NOT NULL,
    status    TEXT NOT NULL,
    evidence  TEXT NOT NULL DEFAULT '[]',
    score     INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS album_status_artist ON album_status (artist_id);
CREATE TABLE IF NOT EXISTS versions (
    track_id  TEXT PRIMARY KEY,
    group_key TEXT NOT NULL,
    artist_id TEXT NOT NULL,
    status    TEXT NOT NULL,
    alt_of    TEXT
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS versions_group ON versions (group_key);
CREATE INDEX IF NOT EXISTS versions_artist ON versions (artist_id);
UPDATE sync_state SET last_full_sync_at = NULL;
"#,
    // v30: the library doctor (doctor::). file_tags keeps each file's own
    // album, album artist and year (read again at the scan's background
    // priority). doctor_findings holds what the last check of each album
    // artist found (JSON), doctor_artists what that check saw (a signature,
    // so unchanged artists are skipped), and doctor_covers each album
    // cover's size in pixels, read from the image's first bytes.
    r#"
ALTER TABLE file_tags ADD COLUMN album TEXT;
ALTER TABLE file_tags ADD COLUMN album_artist TEXT;
ALTER TABLE file_tags ADD COLUMN year INTEGER;
CREATE TABLE IF NOT EXISTS doctor_findings (
    id        TEXT PRIMARY KEY,
    artist_id TEXT NOT NULL,
    kind      TEXT NOT NULL,
    body      TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS doctor_findings_artist ON doctor_findings (artist_id);
CREATE TABLE IF NOT EXISTS doctor_artists (
    artist_id  TEXT PRIMARY KEY,
    sig        TEXT NOT NULL,
    checked_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS doctor_covers (
    album_id   TEXT PRIMARY KEY,
    thumb      TEXT NOT NULL,
    width      INTEGER,
    height     INTEGER,
    checked_at INTEGER NOT NULL
) WITHOUT ROWID;
"#,
    // v31: identify by sound (soundid::). sound_ids keeps, per song and the
    // file it was made from, its fingerprint until the lookup is done, then
    // the MusicBrainz recording it sounds like (or none). song_index gets
    // that recording as sound_mbid, the matcher's fingerprint tier.
    r#"
CREATE TABLE IF NOT EXISTS sound_ids (
    track_id       TEXT PRIMARY KEY,
    part_key       TEXT NOT NULL,
    status         TEXT NOT NULL,
    fingerprint    TEXT,
    duration_s     INTEGER,
    recording_mbid TEXT,
    title          TEXT,
    artist         TEXT,
    album          TEXT,
    score          REAL,
    checked_at     INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS sound_ids_status ON sound_ids (status);
ALTER TABLE song_index ADD COLUMN sound_mbid TEXT;
CREATE INDEX IF NOT EXISTS song_index_sound ON song_index (sound_mbid) WHERE sound_mbid IS NOT NULL;
"#,
    // v32: lyrics checked against the recording (lyrics::checker). lyrics_check
    // keeps a verdict per song, candidate and text hash (with the measured
    // offsets); lyrics_heard keeps the words heard in each window so a new
    // candidate is judged without transcribing again. lyrics_choice keeps
    // the user's pick and timing offset per song (lyrics::choice).
    r#"
CREATE TABLE IF NOT EXISTS lyrics_check (
    track_id   TEXT NOT NULL,
    cand_key   TEXT NOT NULL,
    text_hash  TEXT NOT NULL,
    verdict    TEXT NOT NULL,
    score      REAL NOT NULL,
    points     TEXT NOT NULL DEFAULT '[]',
    checked_at INTEGER NOT NULL,
    expires_at INTEGER,
    PRIMARY KEY (track_id, cand_key, text_hash)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS lyrics_heard (
    track_id   TEXT NOT NULL,
    start_ms   INTEGER NOT NULL,
    end_ms     INTEGER NOT NULL,
    words      TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (track_id, start_ms)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS lyrics_choice (
    track_id   TEXT PRIMARY KEY,
    pick       TEXT,
    offset_ms  INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL
) WITHOUT ROWID;
"#,
    // v33: play times in the listen log are unix ms everywhere. Older builds
    // wrote seconds; any value too small to be a ms time since 2001 is one of
    // those and is moved to ms. Stats are then counted again from scratch.
    r#"
UPDATE listen_log SET started_at = started_at * 1000 WHERE started_at < 1000000000000;
UPDATE listen_log SET ended_at = ended_at * 1000 WHERE ended_at IS NOT NULL AND ended_at < 1000000000000;
DELETE FROM stats_hour;
DELETE FROM stats_song_day;
DELETE FROM stats_artist_day;
DELETE FROM stats_album_day;
DELETE FROM stats_genre_day;
DELETE FROM stats_song;
DELETE FROM stats_artist;
DELETE FROM stats_album;
DELETE FROM stats_dirty;
INSERT OR IGNORE INTO stats_dirty
    SELECT DISTINCT CAST(julianday(date(started_at / 1000, 'unixepoch', 'localtime')) - 2440587.5 AS INTEGER) FROM listen_log;
INSERT OR IGNORE INTO stats_dirty
    SELECT DISTINCT CAST(julianday(date(played_at / 1000, 'unixepoch', 'localtime')) - 2440587.5 AS INTEGER) FROM imported_plays;
"#,
    // v34: sharing transcriptions to LRCLIB (lyrics::share). Per song, when
    // the user reviewed the lyrics and when they shared them.
    r#"
CREATE TABLE IF NOT EXISTS lyrics_share (
    track_id    TEXT PRIMARY KEY,
    reviewed_at INTEGER,
    shared_at   INTEGER
) WITHOUT ROWID;
"#,
    // v35: release status from whichever tags a library uses
    // (tags::provenance). file_tags keeps the raw STATUS, VERSION, Picard
    // release status and type and the custom tag's value (with the tag name
    // it was read for), plus the file's status and provenance note worked
    // out from them. album_tags keeps the album's status from its files and
    // whether it mixes released and other material.
    r#"
ALTER TABLE file_tags ADD COLUMN tag_status TEXT;
ALTER TABLE file_tags ADD COLUMN version_note TEXT;
ALTER TABLE file_tags ADD COLUMN mb_status TEXT;
ALTER TABLE file_tags ADD COLUMN mb_type TEXT;
ALTER TABLE file_tags ADD COLUMN custom_status TEXT;
ALTER TABLE file_tags ADD COLUMN custom_key TEXT NOT NULL DEFAULT '';
ALTER TABLE file_tags ADD COLUMN release TEXT;
ALTER TABLE file_tags ADD COLUMN provenance TEXT;
ALTER TABLE album_tags ADD COLUMN release TEXT;
ALTER TABLE album_tags ADD COLUMN mixed INTEGER NOT NULL DEFAULT 0;
"#,
    // v36: a no match needs two windows of the song to agree
    // (lyrics::check::agree). Older ones were heard in one window, so they
    // go and the check judges those songs again; until then the lyrics
    // found are shown, not a transcription it led to (kept, and offered
    // under "Wrong lyrics?").
    r#"
DELETE FROM lyrics_check WHERE verdict = 'noMatch';
"#,
    // v37: the sound of each song (analysis::store), worked out on this
    // computer for mixing: the beat grid at its start and end, key, energy,
    // loudness over time, cue points and a feature vector. Keyed by track
    // with the file it came from; a changed file is done again.
    r#"
CREATE TABLE IF NOT EXISTS track_analysis (
    track_id       TEXT PRIMARY KEY,
    part_key       TEXT NOT NULL,
    status         TEXT NOT NULL,
    version        INTEGER NOT NULL,
    source         TEXT NOT NULL DEFAULT 'local',
    duration_ms    INTEGER,
    bpm            REAL,
    beat_conf      REAL,
    in_downbeat_ms REAL,
    in_beat_ms     REAL,
    in_conf        REAL,
    in_down_conf   REAL,
    out_downbeat_ms REAL,
    out_beat_ms    REAL,
    out_conf       REAL,
    out_down_conf  REAL,
    musical_key    INTEGER,
    key_conf       REAL,
    energy         REAL,
    loudness_db    REAL,
    cue_in_ms      INTEGER,
    cue_out_ms     INTEGER,
    intro_end_ms   INTEGER,
    outro_start_ms INTEGER,
    starts_hot     INTEGER NOT NULL DEFAULT 0,
    ends_hot       INTEGER NOT NULL DEFAULT 0,
    sections       TEXT,
    features       TEXT,
    analysed_at    INTEGER NOT NULL
) WITHOUT ROWID;
"#,
    // v38: track_analysis as an ordinary rowid table. Its rows carry a few
    // kilobytes of JSON (loudness over time), which a WITHOUT ROWID table
    // stores poorly.
    r#"
CREATE TABLE track_analysis_new (
    track_id       TEXT PRIMARY KEY,
    part_key       TEXT NOT NULL,
    status         TEXT NOT NULL,
    version        INTEGER NOT NULL,
    source         TEXT NOT NULL DEFAULT 'local',
    duration_ms    INTEGER,
    bpm            REAL,
    beat_conf      REAL,
    in_downbeat_ms REAL,
    in_beat_ms     REAL,
    in_conf        REAL,
    in_down_conf   REAL,
    out_downbeat_ms REAL,
    out_beat_ms    REAL,
    out_conf       REAL,
    out_down_conf  REAL,
    musical_key    INTEGER,
    key_conf       REAL,
    energy         REAL,
    loudness_db    REAL,
    cue_in_ms      INTEGER,
    cue_out_ms     INTEGER,
    intro_end_ms   INTEGER,
    outro_start_ms INTEGER,
    starts_hot     INTEGER NOT NULL DEFAULT 0,
    ends_hot       INTEGER NOT NULL DEFAULT 0,
    sections       TEXT,
    features       TEXT,
    analysed_at    INTEGER NOT NULL
);
INSERT INTO track_analysis_new (track_id, part_key, status, version, source, duration_ms, bpm, beat_conf, in_downbeat_ms, in_beat_ms, in_conf, in_down_conf, out_downbeat_ms, out_beat_ms, out_conf, out_down_conf, musical_key, key_conf, energy, loudness_db, cue_in_ms, cue_out_ms, intro_end_ms, outro_start_ms, starts_hot, ends_hot, sections, features, analysed_at) SELECT track_id, part_key, status, version, source, duration_ms, bpm, beat_conf, in_downbeat_ms, in_beat_ms, in_conf, in_down_conf, out_downbeat_ms, out_beat_ms, out_conf, out_down_conf, musical_key, key_conf, energy, loudness_db, cue_in_ms, cue_out_ms, intro_end_ms, outro_start_ms, starts_hot, ends_hot, sections, features, analysed_at FROM track_analysis;
DROP TABLE track_analysis;
ALTER TABLE track_analysis_new RENAME TO track_analysis;
"#,
    // v39: the sound map (soundmap::store): a point per analysed song, with
    // the file it came from, and the projection that placed them.
    r#"
CREATE TABLE IF NOT EXISTS sound_map (
    track_id TEXT PRIMARY KEY,
    part_key TEXT NOT NULL,
    x        REAL NOT NULL,
    y        REAL NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS sound_map_layout (
    id       INTEGER PRIMARY KEY CHECK (id = 1),
    version  INTEGER NOT NULL,
    basis    TEXT NOT NULL,
    built_at INTEGER NOT NULL
);
"#,
    // v40: songs whose analysis the sound map can't use, marked by the
    // analysis they had (so a new analysis is tried again), and an index for
    // loading one area of the map.
    r#"
CREATE TABLE IF NOT EXISTS sound_map_skip (
    track_id    TEXT PRIMARY KEY,
    part_key    TEXT NOT NULL,
    analysed_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS sound_map_xy ON sound_map (x, y);
"#,
    // v41: imported plays keep their folded artist, title and album
    // (identity::fold, filled on insert; older rows are filled by
    // import::played::fill_folds), so plays with no library match can be
    // grouped by song and by album. The two partial indexes cover those
    // groupings; the third finds rows still to fold.
    r#"
ALTER TABLE imported_plays ADD COLUMN artist_fold TEXT;
ALTER TABLE imported_plays ADD COLUMN title_fold TEXT;
ALTER TABLE imported_plays ADD COLUMN album_fold TEXT;
CREATE INDEX IF NOT EXISTS imported_plays_unmatched_song
    ON imported_plays (artist_fold, title_fold, played_at, ms_played, source, rating_key) WHERE rating_key IS NULL;
CREATE INDEX IF NOT EXISTS imported_plays_unmatched_album
    ON imported_plays (artist_fold, album_fold, title_fold, played_at, ms_played, source, rating_key) WHERE rating_key IS NULL;
CREATE INDEX IF NOT EXISTS imported_plays_unfolded ON imported_plays (id) WHERE title_fold IS NULL;
"#,
    // v42: transcription timing (lyrics::transcribe::engine::TIMING_VERSION).
    // Words used to start where their first token ends. lyrics_auto_timing
    // keeps the timing a transcription was made with (none: the old one), so
    // each is moved once. Words heard by the check had the same lean, so they go,
    // and so do the offsets measured from them (judged again when next asked).
    // lyrics_official_check: when a transcribed song was last looked at for
    // official synced lyrics.
    r#"
CREATE TABLE IF NOT EXISTS lyrics_auto_timing (
    track_id TEXT PRIMARY KEY,
    timing   INTEGER NOT NULL
) WITHOUT ROWID;
DELETE FROM lyrics_heard;
DELETE FROM lyrics_check WHERE verdict IN ('match', 'matchOffset') AND points != '[]';
CREATE TABLE IF NOT EXISTS lyrics_official_check (
    track_id   TEXT PRIMARY KEY,
    checked_at INTEGER NOT NULL
) WITHOUT ROWID;
"#,
    // v43: sleeve notes (sleeve::). file_tags keeps each file's credits and
    // release facts as JSON (read again at tags::CACHE_VERSION 4), and
    // tag_credits lists its people for credit pages. sleeve_credits is what
    // the other sources (Plex, MusicBrainz, Discogs) credited on an album, as
    // last shown in its sleeve notes: track_id '' for the album itself.
    r#"
ALTER TABLE file_tags ADD COLUMN sleeve TEXT;
CREATE TABLE IF NOT EXISTS tag_credits (
    part_key   TEXT NOT NULL,
    person_key TEXT NOT NULL,
    name       TEXT NOT NULL,
    role       TEXT NOT NULL,
    detail     TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (part_key, person_key, role, detail)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS tag_credits_person ON tag_credits (person_key);
CREATE TABLE IF NOT EXISTS sleeve_credits (
    album_id   TEXT NOT NULL,
    track_id   TEXT NOT NULL,
    person_key TEXT NOT NULL,
    name       TEXT NOT NULL,
    role       TEXT NOT NULL,
    detail     TEXT NOT NULL DEFAULT '',
    sources    TEXT NOT NULL,
    PRIMARY KEY (album_id, track_id, person_key, role, detail)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS sleeve_credits_person ON sleeve_credits (person_key);
"#,
    // v44: crates (digging::). album_facts keeps an album's label and studios
    // as its sleeve notes last put them together, folded for grouping. The
    // role indexes let crates read every producer credit without a scan.
    r#"
CREATE TABLE IF NOT EXISTS album_facts (
    album_id TEXT NOT NULL,
    kind     TEXT NOT NULL,
    fact_key TEXT NOT NULL,
    name     TEXT NOT NULL,
    PRIMARY KEY (album_id, kind, fact_key)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS album_facts_kind ON album_facts (kind, fact_key);
CREATE INDEX IF NOT EXISTS tag_credits_role ON tag_credits (role, person_key);
CREATE INDEX IF NOT EXISTS sleeve_credits_role ON sleeve_credits (role, person_key);
"#,
    // v45: sync entries in namespaces a newer Platter wrote and this build
    // doesn't know yet (sync::store). Kept as they came, never applied,
    // passed on to the user's other devices, and moved into sync_entries
    // once a build learns the namespace.
    r#"
CREATE TABLE IF NOT EXISTS sync_entries_unknown (
    ns     TEXT NOT NULL,
    key    TEXT NOT NULL,
    value  TEXT,
    ts     INTEGER NOT NULL,
    device TEXT NOT NULL,
    PRIMARY KEY (ns, key)
) WITHOUT ROWID;
"#,
    // v46: the MusicBrainz id Plex matched each artist to, so an artist who
    // renamed (two Plex artists, one id) counts as one in stats (stats::aliases).
    r#"
ALTER TABLE artists ADD COLUMN mbid TEXT;
CREATE INDEX IF NOT EXISTS artists_mbid ON artists (mbid) WHERE mbid IS NOT NULL;
"#,
    // v47: artists read before v46 have no MusicBrainz id yet, and only a
    // full read carries the guids: the next library sync is a full one, so
    // names of one artist join without waiting for it.
    r#"
UPDATE sync_state SET last_full_sync_at = NULL;
"#,
    // v48: bringing music over from another app (import::bring). The
    // sources the user brought over (their likes and playlists go to the
    // server), the server playlist each imported playlist became (keyed by
    // source and folded name, so a newer file fills the same one; `gone`
    // once the user deleted it), the songs already liked or added to each
    // (never added twice, and not again after the user takes one out), and
    // the albums asked of Lidarr with how each went.
    r#"
CREATE TABLE IF NOT EXISTS import_bring_sources (
    source     TEXT PRIMARY KEY,
    brought_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS import_bring_lists (
    target      TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    playlist_id TEXT,
    gone        INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS import_bring_applied (
    target   TEXT NOT NULL,
    track_id TEXT NOT NULL,
    PRIMARY KEY (target, track_id)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS import_bring_albums (
    key              TEXT PRIMARY KEY,
    artist           TEXT NOT NULL,
    album            TEXT NOT NULL,
    asked_at         INTEGER NOT NULL,
    state            TEXT NOT NULL DEFAULT 'picking',
    release_group_id TEXT,
    reason           TEXT
);
"#,
    // v49: how each transcription was heard (lyrics::transcribe::store
    // HEARD_*), so ones made before the title hint, the sure check and the
    // separated voice are done again in the background. Those already here
    // were made the old way.
    r#"
CREATE TABLE IF NOT EXISTS lyrics_auto_heard (
    track_id TEXT PRIMARY KEY,
    heard    INTEGER NOT NULL
) WITHOUT ROWID;
INSERT OR IGNORE INTO lyrics_auto_heard (track_id, heard) SELECT track_id, 1 FROM user_lyrics WHERE auto IS NOT NULL;
INSERT OR IGNORE INTO lyrics_auto_heard (track_id, heard) SELECT track_id, 1 FROM lyrics_auto_empty;
"#,
    // v50: explicit marks from Deezer for songs whose files don't say
    // (crate::explicit). `explicit_found` has a row per song Deezer answered
    // for, `explicit_check` one per album asked, with when to ask again.
    r#"
CREATE TABLE IF NOT EXISTS explicit_found (
    track_id TEXT PRIMARY KEY,
    album_id TEXT NOT NULL,
    explicit INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS explicit_found_album ON explicit_found (album_id);
CREATE TABLE IF NOT EXISTS explicit_check (
    album_id   TEXT PRIMARY KEY,
    found      INTEGER NOT NULL,
    checked_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
) WITHOUT ROWID;
"#,
    // v51: what deleted playlists held, so they can be brought back
    // (db::playlists::keep_deleted). `gone` = 1 when the server lost it
    // rather than it being deleted here. Kept 30 days.
    r#"
CREATE TABLE IF NOT EXISTS playlist_trash (
    pk          INTEGER PRIMARY KEY,
    playlist_id TEXT NOT NULL,
    title       TEXT NOT NULL,
    summary     TEXT,
    track_ids   TEXT NOT NULL,
    gone        INTEGER NOT NULL DEFAULT 0,
    deleted_at  INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS playlist_trash_playlist ON playlist_trash (playlist_id);
"#,
    // v52: songs that left the server (db::gone), so the library can say
    // what went and when. Kept 30 days. `seen` = the listener looked.
    // playlist_trash.seen does the same for playlists the server lost.
    r#"
CREATE TABLE IF NOT EXISTS tracks_gone (
    track_id     TEXT PRIMARY KEY,
    title        TEXT NOT NULL,
    album_id     TEXT NOT NULL,
    album_title  TEXT NOT NULL,
    artist_title TEXT NOT NULL,
    thumb        TEXT,
    gone_at      INTEGER NOT NULL,
    seen         INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
ALTER TABLE playlist_trash ADD COLUMN seen INTEGER NOT NULL DEFAULT 0;
"#,
    // v53: each song's own loudness (LUFS) for leveling song by song
    // (db::trackaudio): the server's value from track detail, and the one
    // Platter measured while the song played from start to end.
    // measured_key is the part key it was measured on, so a replaced file
    // is measured again. Loudness fetched before is asked for again on the
    // next play, to pick up each song's own value.
    r#"
ALTER TABLE tracks ADD COLUMN server_lufs REAL;
ALTER TABLE tracks ADD COLUMN measured_lufs REAL;
ALTER TABLE tracks ADD COLUMN measured_peak REAL;
ALTER TABLE tracks ADD COLUMN measured_key TEXT;
UPDATE tracks SET loudness_at = NULL;
"#,
    // v54: a gone song's length, so lyrics work on a song the server gave a
    // new id (a new copy of it) follows it there (db::gone::carry_lyrics).
    r#"
ALTER TABLE tracks_gone ADD COLUMN duration_ms INTEGER;
"#,
    // v55: songs that left the connected account's lists (import::leaving),
    // and which songs on a brought-over list bringing it over put there.
    // The playlists were made by it; a liked song may have been liked before.
    r#"
ALTER TABLE import_bring_applied ADD COLUMN ours INTEGER NOT NULL DEFAULT 0;
UPDATE import_bring_applied SET ours = 1 WHERE substr(target, 1, 3) = 'pl:';
CREATE TABLE IF NOT EXISTS import_bring_leaving (
    target   TEXT NOT NULL,
    track_id TEXT NOT NULL,
    left_at  INTEGER NOT NULL,
    agreed   INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (target, track_id)
) WITHOUT ROWID;
"#,
    // v56: what an album's quality mark is worked out from, on its own: the
    // library list asks for every album's, and read every song in full.
    r#"
CREATE INDEX IF NOT EXISTS tracks_album_quality ON tracks (album_id, codec, bit_depth, sample_rate);
"#,
    // v57: lyrics saved in the music files themselves (tags::store), and the
    // transcription behind a song's own lyrics, for their timing
    // (lyrics::user).
    r#"
CREATE TABLE IF NOT EXISTS file_lyrics (
    part_key TEXT PRIMARY KEY,
    body     TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS user_lyrics_heard (
    track_id TEXT PRIMARY KEY,
    body     TEXT NOT NULL,
    -- The file it was heard in. NULL: whichever the song has.
    part     TEXT
) WITHOUT ROWID;
"#,
    // v58: songs transcribed again without a better result, and how (the
    // model, and the numbers of lyrics_auto_heard), so they aren't tried
    // again the same way.
    r#"
CREATE TABLE IF NOT EXISTS lyrics_auto_tried (
    track_id TEXT PRIMARY KEY,
    model    TEXT NOT NULL,
    heard    INTEGER NOT NULL
) WITHOUT ROWID;
"#,
    // v59: v58 as a build of the same day made it had no model column, and
    // CREATE IF NOT EXISTS left that table as it was. It only remembers
    // tries, so it starts again.
    r#"
DROP TABLE IF EXISTS lyrics_auto_tried;
CREATE TABLE lyrics_auto_tried (
    track_id TEXT PRIMARY KEY,
    model    TEXT NOT NULL,
    heard    INTEGER NOT NULL
) WITHOUT ROWID;
"#,
    // v60: "Ye" folds to "kanye west" (identity::fold::RENAMED), so what was
    // brought over under the new name finds the music filed under the old
    // one. Plays are folded again by import::played::fill_folds.
    r#"
UPDATE import_songs SET artist_fold = 'kanye west' WHERE artist_fold = 'ye';
UPDATE OR REPLACE import_albums SET artist_fold = 'kanye west' WHERE artist_fold = 'ye';
UPDATE OR REPLACE song_index SET artist_fold = 'kanye west' WHERE artist_fold = 'ye';
UPDATE imported_plays SET title_fold = NULL WHERE artist_fold = 'ye';
-- The other artists a song or album credits (a JSON list), to find music
-- filed under one of them.
ALTER TABLE import_songs ADD COLUMN also TEXT;
ALTER TABLE import_albums ADD COLUMN also TEXT;
-- One artist under several names in one library: the name each of the others
-- shows as there (db::merge).
CREATE TABLE IF NOT EXISTS artist_shown (
    id    TEXT PRIMARY KEY,
    shown TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS artist_shown_as ON artist_shown (shown);
-- The library's own tables are worked out again at the next sync.
DELETE FROM kv WHERE key = 'library.derived';
"#,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v59_mends_lyrics_tries_made_without_the_model() {
        let mut c = Connection::open_in_memory().unwrap();
        migrate_to(&mut c, 57).unwrap();
        c.execute_batch("CREATE TABLE lyrics_auto_tried (track_id TEXT PRIMARY KEY, heard INTEGER NOT NULL) WITHOUT ROWID; PRAGMA user_version = 58;").unwrap();
        migrate(&mut c).unwrap();
        c.execute("INSERT INTO lyrics_auto_tried (track_id, model, heard) VALUES ('t1', 'small', 3)", []).unwrap();
        let m: String = c.query_row("SELECT model FROM lyrics_auto_tried", [], |r| r.get(0)).unwrap();
        assert_eq!(m, "small");
    }

    #[test]
    fn v55_takes_the_playlists_it_made_as_its_own_but_not_old_likes() {
        let mut c = Connection::open_in_memory().unwrap();
        migrate_to(&mut c, 54).unwrap();
        c.execute("INSERT INTO import_bring_applied (target, track_id) VALUES ('pl:lists:road trip', 't1'), ('liked:lists', 't2')", []).unwrap();
        migrate(&mut c).unwrap();
        let ours = |t: &str| c.query_row("SELECT ours FROM import_bring_applied WHERE track_id = ?1", [t], |r| r.get::<_, bool>(0)).unwrap();
        assert_eq!((ours("t1"), ours("t2")), (true, false));
    }

    #[test]
    fn v60_files_a_changed_name_with_the_old_one() {
        let mut c = Connection::open_in_memory().unwrap();
        migrate_to(&mut c, 59).unwrap();
        for artist in ["ye", "kanye west", "yearling"] {
            c.execute("INSERT INTO import_albums (source, artist_fold, album_fold, artist, album) VALUES ('lists', ?1, 'night engine', 'x', 'x')", [artist]).unwrap();
        }
        c.execute(
            "INSERT INTO song_index (track_id, artist_fold, title_fold, version_fold, album_fold, artist_id) VALUES ('t', 'ye', 'a', '', 'b', 'r')",
            [],
        )
        .unwrap();
        c.execute("INSERT INTO kv (key, value) VALUES ('library.derived', '1')", []).unwrap();
        migrate(&mut c).unwrap();
        let n = |sql: &str| c.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(n("SELECT count(*) FROM import_albums"), 2, "the two rows of one album are one");
        assert_eq!(n("SELECT count(*) FROM song_index WHERE artist_fold = 'kanye west'"), 1);
        assert_eq!(n("SELECT count(*) FROM kv WHERE key = 'library.derived'"), 0, "worked out again at the next sync");
    }

    #[test]
    fn v35_keeps_release_status_tags_and_old_rows_read_again() {
        let mut c = Connection::open_in_memory().unwrap();
        migrate_to(&mut c, 34).unwrap();
        c.execute("INSERT INTO file_tags (part_key, status, scanned_at, ver) VALUES ('/p/1', 'ok', 1, 2)", []).unwrap();
        c.execute("INSERT INTO album_tags (album_id, version) VALUES ('al', 'leak')", []).unwrap();
        migrate(&mut c).unwrap();
        let (key, release): (String, Option<String>) =
            c.query_row("SELECT custom_key, release FROM file_tags WHERE part_key = '/p/1'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((key.as_str(), release), ("", None), "Auto, nothing worked out yet");
        let (version, mixed): (String, i64) =
            c.query_row("SELECT version, mixed FROM album_tags WHERE album_id = 'al'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((version.as_str(), mixed), ("leak", 0));
        c.execute(
            "UPDATE file_tags SET tag_status = 'Leaked', version_note = 'OG file', mb_status = 'bootleg', mb_type = 'album',
                 custom_status = 'x', provenance = 'OG file', release = 'leaked' WHERE part_key = '/p/1'",
            [],
        )
        .unwrap();
        // Rows an older build read are read again for the new tags.
        const { assert!(2 < crate::tags::CACHE_VERSION) };
    }

    #[test]
    fn play_times_written_in_seconds_move_to_ms() {
        let mut c = Connection::open_in_memory().unwrap();
        // Up to v32, before play times moved to ms.
        migrate_to(&mut c, 32).unwrap();
        // One play from an older build (seconds) and one already in ms.
        c.execute_batch(
            "INSERT INTO listen_log (rating_key, started_at, ended_at, duration_ms) VALUES ('a', 1760000000, 1760000200, 200000);
             INSERT INTO listen_log (rating_key, started_at, ended_at, duration_ms) VALUES ('b', 1760000000000, 1760000200000, 200000);",
        )
        .unwrap();
        migrate(&mut c).unwrap();
        let rows: Vec<(i64, i64)> = c
            .prepare("SELECT started_at, ended_at FROM listen_log ORDER BY rating_key")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(rows, vec![(1_760_000_000_000, 1_760_000_200_000), (1_760_000_000_000, 1_760_000_200_000)]);
        // Stats count the plays again on their real day, not in 1970.
        let dirty: i64 = c.query_row("SELECT min(day) FROM stats_dirty", [], |r| r.get(0)).unwrap();
        assert!(dirty > 20_000, "a 2025 day, not 1970: {dirty}");
    }

    #[test]
    fn migrates_fresh_db_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let mut c = open_writer(&path).unwrap();
        migrate(&mut c).unwrap();
        migrate(&mut c).unwrap();
        let v: i64 = c.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        let mode: String = c.pragma_query_value(None, "journal_mode", |r| r.get(0)).unwrap();
        assert_eq!(mode.to_lowercase(), "wal");
        // FTS5 is compiled into the bundled SQLite.
        c.execute("INSERT INTO artists (id, title, sort_title) VALUES ('1', 'Beyoncé', 'Beyonce')", [])
            .unwrap();
        let n: i64 = c
            .query_row("SELECT count(*) FROM artists_fts WHERE artists_fts MATCH 'beyon*'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
        let r = open_reader(&path).unwrap();
        assert!(r.execute("DELETE FROM artists", []).is_err(), "reader is read-only");
    }

    #[test]
    fn v3_adds_artist_summary_and_similar_and_makes_the_next_sync_full() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = open_writer(&dir.path().join("t.db")).unwrap();
        c.execute_batch(MIGRATIONS[0]).unwrap();
        c.execute_batch(MIGRATIONS[1]).unwrap();
        c.pragma_update(None, "user_version", 2).unwrap();
        c.execute("INSERT INTO artists (id, title, sort_title) VALUES ('1', 'A', 'A')", []).unwrap();
        c.execute(
            "INSERT INTO sync_state (id, section_id, section_uuid, last_sync_at, last_full_sync_at)
             VALUES (1, '1', 'u', 100, 100)",
            [],
        )
        .unwrap();
        migrate(&mut c).unwrap();
        let (summary, similar, at): (Option<String>, String, Option<i64>) = c
            .query_row("SELECT summary, similar, similar_fetched_at FROM artists", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!((summary, similar.as_str(), at), (None, "[]", None));
        let full: Option<i64> = c.query_row("SELECT last_full_sync_at FROM sync_state", [], |r| r.get(0)).unwrap();
        assert_eq!(full, None);
    }

    #[test]
    fn v5_names_every_playlist_row_and_refetches_items() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = open_writer(&dir.path().join("t.db")).unwrap();
        for m in &MIGRATIONS[..4] {
            c.execute_batch(m).unwrap();
        }
        c.pragma_update(None, "user_version", 4).unwrap();
        c.execute("INSERT INTO playlists (id, title, track_count, duration_ms) VALUES ('p', 'P', 2, 500)", []).unwrap();
        c.execute("INSERT INTO playlist_items (playlist_id, position, track_id) VALUES ('p', 0, 't'), ('p', 1, 't')", [])
            .unwrap();
        migrate(&mut c).unwrap();
        let ids: Vec<String> = c
            .prepare("SELECT item_id FROM playlist_items ORDER BY position")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1], "the same song twice still has two names");
        assert!(ids.iter().all(|i| i.starts_with("local:")));
        let d: i64 = c.query_row("SELECT duration_ms FROM playlists", [], |r| r.get(0)).unwrap();
        assert_eq!(d, -1, "differs from Plex, so the next sync refetches the items");
    }

    #[test]
    fn v53_adds_song_loudness_and_asks_again_for_fetched_loudness() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = open_writer(&dir.path().join("t.db")).unwrap();
        for m in &MIGRATIONS[..52] {
            c.execute_batch(m).unwrap();
        }
        c.pragma_update(None, "user_version", 52).unwrap();
        c.execute(
            "INSERT INTO tracks (id, title, album_id, album_title, artist_id, artist_title, part_key, gain_db, loudness_at)
             VALUES ('t', 'T', 'a', 'A', 'r', 'R', '/p', -11.0, 5)",
            [],
        )
        .unwrap();
        migrate(&mut c).unwrap();
        let (gain, at): (Option<f64>, Option<i64>) =
            c.query_row("SELECT gain_db, loudness_at FROM tracks WHERE id = 't'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((gain, at), (Some(-11.0), None));
        let n: i64 = c
            .query_row(
                "SELECT count(*) FROM pragma_table_info('tracks') WHERE name IN
                 ('server_lufs', 'measured_lufs', 'measured_peak', 'measured_key')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 4);
    }

    #[test]
    fn v8_adds_loudness_and_silence_columns_to_tracks() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = open_writer(&dir.path().join("t.db")).unwrap();
        for m in &MIGRATIONS[..7] {
            c.execute_batch(m).unwrap();
        }
        c.pragma_update(None, "user_version", 7).unwrap();
        migrate(&mut c).unwrap();
        let n: i64 = c
            .query_row(
                "SELECT count(*) FROM pragma_table_info('tracks') WHERE name IN
                 ('gain_db', 'album_gain_db', 'peak', 'album_peak', 'loudness_at', 'head_silence_ms', 'tail_silence_ms')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 7);
    }

    #[test]
    fn v6_adds_the_artist_info_cache() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = open_writer(&dir.path().join("t.db")).unwrap();
        for m in &MIGRATIONS[..5] {
            c.execute_batch(m).unwrap();
        }
        c.pragma_update(None, "user_version", 5).unwrap();
        migrate(&mut c).unwrap();
        c.execute(
            "INSERT INTO artist_info (artist_id, source, data, fetched_at, expires_at) VALUES ('1', 'wikipedia', NULL, 1, 2)",
            [],
        )
        .unwrap();
        let n: i64 = c.query_row("SELECT count(*) FROM artist_info", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn v7_likes_migration_adds_rating_columns_and_queue_and_makes_the_next_sync_full() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = open_writer(&dir.path().join("t.db")).unwrap();
        let before = 6; // v7 is the likes migration
        for m in &MIGRATIONS[..before] {
            c.execute_batch(m).unwrap();
        }
        c.pragma_update(None, "user_version", before as i64).unwrap();
        c.execute(
            "INSERT INTO sync_state (id, section_id, section_uuid, last_sync_at, last_full_sync_at)
             VALUES (1, '1', 'u', 100, 100)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO tracks (id, title, album_id, album_title, artist_id, artist_title, part_key, user_rating)
             VALUES ('t', 'T', 'a', 'A', 'r', 'R', '/p', 10)",
            [],
        )
        .unwrap();
        migrate(&mut c).unwrap();
        let (at, genres): (Option<i64>, String) =
            c.query_row("SELECT rated_at, genres FROM tracks", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((at, genres.as_str()), (None, "[]"));
        let full: Option<i64> = c.query_row("SELECT last_full_sync_at FROM sync_state", [], |r| r.get(0)).unwrap();
        assert_eq!(full, None);
        c.execute("INSERT INTO rating_ops (track_id, rating, created_at) VALUES ('t', NULL, 1)", []).unwrap();
        assert!(
            c.execute("INSERT INTO rating_ops (track_id, rating, created_at) VALUES ('t', 10, 2)", []).is_err(),
            "one queued rating per track"
        );
    }

    #[test]
    fn share_links_migration_adds_the_link_cache() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = open_writer(&dir.path().join("t.db")).unwrap();
        migrate(&mut c).unwrap();
        c.execute("INSERT INTO share_links (key, url, fetched_at, expires_at) VALUES ('k', NULL, 1, 2)", []).unwrap();
        assert!(
            c.execute("INSERT INTO share_links (key, url, fetched_at, expires_at) VALUES ('k', 'u', 1, 2)", []).is_err(),
            "one row per lookup"
        );
    }

    #[test]
    fn v10_adds_the_discord_art_cache() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = open_writer(&dir.path().join("t.db")).unwrap();
        migrate(&mut c).unwrap();
        const { assert!(SCHEMA_VERSION >= 10) };
        c.execute(
            "INSERT INTO discord_art (album_id, url, source, fetched_at, expires_at) VALUES ('1', NULL, 'caa', 1, 2)",
            [],
        )
        .unwrap();
        assert!(
            c.execute("INSERT INTO discord_art (album_id, url, source, fetched_at, expires_at) VALUES ('1', 'u', 'imgur', 1, 2)", [])
                .is_err(),
            "one row per album"
        );
    }

    #[test]
    fn discord_art_gets_upload_hosts_and_keeps_earlier_links() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = open_writer(&dir.path().join("t.db")).unwrap();
        let before = MIGRATIONS.iter().position(|m| m.contains("link_expires_at")).unwrap();
        migrate_to(&mut c, before).unwrap();
        c.execute_batch(
            "INSERT INTO discord_art (album_id, url, source, fetched_at, expires_at) VALUES
                 ('1', 'https://files.catbox.moe/a.jpg', 'catbox', 1, 9223372036854775807),
                 ('2', NULL, 'caa', 1, 2)",
        )
        .unwrap();
        migrate(&mut c).unwrap();
        let row = |id: &str| {
            c.query_row(
                "SELECT url, host, link_expires_at, expires_at FROM discord_art WHERE album_id = ?1",
                [id],
                |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<i64>>(2)?, r.get::<_, i64>(3)?)),
            )
            .unwrap()
        };
        assert_eq!(row("1"), (Some("https://files.catbox.moe/a.jpg".into()), Some("catbox".into()), None, i64::MAX));
        assert_eq!(row("2"), (None, None, None, 2));
    }

    #[test]
    fn v11_adds_learned_credit_names() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = open_writer(&dir.path().join("t.db")).unwrap();
        for m in &MIGRATIONS[..10] {
            c.execute_batch(m).unwrap();
        }
        c.pragma_update(None, "user_version", 10).unwrap();
        migrate(&mut c).unwrap();
        c.execute("INSERT INTO credit_names (key, name) VALUES ('a, b', 'A, B')", []).unwrap();
        assert!(c.execute("INSERT INTO credit_names (key, name) VALUES ('a, b', 'a, B')", []).is_err(), "one row per name");
    }

    #[test]
    fn v12_adds_the_lyrics_cache() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = open_writer(&dir.path().join("t.db")).unwrap();
        migrate(&mut c).unwrap();
        const { assert!(SCHEMA_VERSION >= 12) };
        c.execute("INSERT INTO lyrics_cache (key, body, fetched_at, expires_at) VALUES ('k', NULL, 1, 2)", []).unwrap();
        assert!(
            c.execute("INSERT INTO lyrics_cache (key, body, fetched_at, expires_at) VALUES ('k', 'x', 1, 2)", []).is_err(),
            "one row per lookup"
        );
    }

    #[test]
    fn v13_adds_the_file_tag_cache() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = open_writer(&dir.path().join("t.db")).unwrap();
        migrate(&mut c).unwrap();
        const { assert!(SCHEMA_VERSION >= 13) };
        let row = "INSERT INTO file_tags (part_key, status, scanned_at) VALUES ('/library/parts/1/2/file.flac', 'ok', 1)";
        c.execute(row, []).unwrap();
        assert!(c.execute(row, []).is_err(), "one row per part key");
        c.execute("INSERT INTO album_tags (album_id, grp, face_id) VALUES ('1', 'g', '1')", []).unwrap();
    }

    #[test]
    fn v14_adds_user_lyrics() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = open_writer(&dir.path().join("t.db")).unwrap();
        migrate(&mut c).unwrap();
        const { assert!(SCHEMA_VERSION >= 14) };
        let row = "INSERT INTO user_lyrics (track_id, body, updated_at) VALUES ('1', 'Hello', 1)";
        c.execute(row, []).unwrap();
        assert!(c.execute(row, []).is_err(), "one row per track");
    }

    #[test]
    fn v18_adds_album_styles_and_moods_and_the_mix_cache() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = open_writer(&dir.path().join("t.db")).unwrap();
        for m in &MIGRATIONS[..17] {
            c.execute_batch(m).unwrap();
        }
        c.pragma_update(None, "user_version", 17).unwrap();
        c.execute(
            "INSERT INTO sync_state (id, section_id, section_uuid, last_sync_at, last_full_sync_at)
             VALUES (1, '1', 'u', 100, 100)",
            [],
        )
        .unwrap();
        c.execute("INSERT INTO albums (id, title, sort_title, artist_id, artist_title) VALUES ('a', 'A', 'A', 'r', 'R')", [])
            .unwrap();
        migrate(&mut c).unwrap();
        let (styles, moods): (String, String) =
            c.query_row("SELECT styles, moods FROM albums", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((styles.as_str(), moods.as_str()), ("[]", "[]"));
        let full: Option<i64> = c.query_row("SELECT last_full_sync_at FROM sync_state", [], |r| r.get(0)).unwrap();
        assert_eq!(full, None);
        c.execute(
            "INSERT INTO mixes (id, kind, position, title, description, color, day, generated_at)
             VALUES ('daily:1', 'daily', 0, 'Daily Mix 1', 'd', '#fff', '2026-10-14', 1)",
            [],
        )
        .unwrap();
        c.execute("INSERT INTO mix_tracks (mix_id, position, track_id) VALUES ('daily:1', 0, 't')", []).unwrap();
        c.execute("DELETE FROM mixes", []).unwrap();
        let n: i64 = c.query_row("SELECT count(*) FROM mix_tracks", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "a mix's songs go with it");
    }

    #[test]
    fn v2_adds_rating_count_and_makes_the_next_sync_full() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = open_writer(&dir.path().join("t.db")).unwrap();
        c.execute_batch(MIGRATIONS[0]).unwrap();
        c.pragma_update(None, "user_version", 1).unwrap();
        c.execute(
            "INSERT INTO sync_state (id, section_id, section_uuid, last_sync_at, last_full_sync_at)
             VALUES (1, '1', 'u', 100, 100)",
            [],
        )
        .unwrap();
        migrate(&mut c).unwrap();
        let full: Option<i64> = c.query_row("SELECT last_full_sync_at FROM sync_state", [], |r| r.get(0)).unwrap();
        assert_eq!(full, None);
        let n: i64 = c
            .query_row("SELECT count(*) FROM pragma_table_info('tracks') WHERE name = 'rating_count'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn v38_keeps_song_analyses_in_a_rowid_table() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = open_writer(&dir.path().join("t.db")).unwrap();
        migrate_to(&mut c, 37).unwrap();
        c.execute(
            "INSERT INTO track_analysis (track_id, part_key, status, version, sections, analysed_at) VALUES ('a', '/p/a', 'ok', 1, '[-12]', 5)",
            [],
        )
        .unwrap();
        migrate(&mut c).unwrap();
        let (part, sections, rowid): (String, String, i64) =
            c.query_row("SELECT part_key, sections, rowid FROM track_analysis WHERE track_id = 'a'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!((part.as_str(), sections.as_str()), ("/p/a", "[-12]"));
        assert!(rowid > 0);
    }
}
