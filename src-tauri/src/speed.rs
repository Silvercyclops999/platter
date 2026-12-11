//! How fast Platter feels on this device: from tapping a song to hearing
//! it, and from opening an album to seeing its songs.
//!
//! The player records first sound itself (a tap that starts a song, until
//! its first sample plays); album pages report how long they took to show
//! their songs. Each keeps its last [`KEEP`] times on this device, in the
//! database's `kv` table so they outlive a restart. Settings shows the
//! typical time and the slow one (one in ten is slower), and the log gets
//! a line per time so a device's log shows them too.

use std::collections::VecDeque;
use std::sync::OnceLock;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::db::DbHandle;
use crate::db::store::{kv_get, kv_set};
use crate::error::{AppError, AppResult};

/// Times kept for each kind.
pub const KEEP: usize = 50;
/// Longer than this is a phone put to sleep mid-load, not a measure of speed.
pub const MAX_MS: u32 = 60_000;
/// Fewer times than this and Settings doesn't say anything yet.
pub const MIN_SAMPLES: usize = 3;
const KV_KEY: &str = "speed.samples";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SpeedKind {
    /// A tap that starts a song, until its first sample plays.
    FirstSound,
    /// Opening an album page, until its songs show.
    AlbumOpen,
}

impl SpeedKind {
    fn label(self) -> &'static str {
        match self {
            SpeedKind::FirstSound => "first sound",
            SpeedKind::AlbumOpen => "album open",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Samples {
    #[serde(default)]
    pub first_sound: VecDeque<u32>,
    #[serde(default)]
    pub album_open: VecDeque<u32>,
}

impl Samples {
    fn list(&mut self, kind: SpeedKind) -> &mut VecDeque<u32> {
        match kind {
            SpeedKind::FirstSound => &mut self.first_sound,
            SpeedKind::AlbumOpen => &mut self.album_open,
        }
    }

    /// Adds a time, dropping the oldest past [`KEEP`]. False (and nothing
    /// kept) for a time that can't be a real one.
    pub fn push(&mut self, kind: SpeedKind, ms: u32) -> bool {
        if ms > MAX_MS {
            return false;
        }
        let l = self.list(kind);
        l.push_back(ms);
        while l.len() > KEEP {
            l.pop_front();
        }
        true
    }

    pub fn report(&self) -> SpeedReport {
        SpeedReport { first_sound: summary(&self.first_sound), album_open: summary(&self.album_open) }
    }
}

/// One kind's times, summed up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeedLine {
    /// Half the times are quicker than this (the median).
    pub typical_ms: u32,
    /// One time in ten is slower than this (the 90th percentile).
    pub slow_ms: u32,
    /// How many times it's from.
    pub count: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeedReport {
    pub first_sound: Option<SpeedLine>,
    pub album_open: Option<SpeedLine>,
}

fn summary(times: &VecDeque<u32>) -> Option<SpeedLine> {
    if times.len() < MIN_SAMPLES {
        return None;
    }
    let mut v: Vec<u32> = times.iter().copied().collect();
    v.sort_unstable();
    let at = |p: usize| v[((v.len() - 1) * p).div_ceil(100)];
    Some(SpeedLine { typical_ms: at(50), slow_ms: at(90), count: v.len() as u32 })
}

struct Speed {
    samples: Mutex<Samples>,
    db: OnceLock<DbHandle>,
}

fn speed() -> &'static Speed {
    static SPEED: OnceLock<Speed> = OnceLock::new();
    SPEED.get_or_init(|| Speed { samples: Mutex::new(Samples::default()), db: OnceLock::new() })
}

fn load(db: &DbHandle) -> Samples {
    db.read(|c| kv_get(c, KV_KEY))
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save(db: &DbHandle, s: &Samples) -> AppResult<()> {
    let json = serde_json::to_string(s).map_err(|e| AppError::Internal(e.to_string()))?;
    db.write(|c| kv_set(c, KV_KEY, &json))
}

/// Keeps times in `db` from now on, picking up the ones it already has
/// (times recorded before this, at startup, are kept too).
pub fn attach(db: DbHandle) {
    let sp = speed();
    let mut saved = load(&db);
    {
        let mut s = sp.samples.lock();
        for kind in [SpeedKind::FirstSound, SpeedKind::AlbumOpen] {
            for ms in s.list(kind).drain(..) {
                saved.push(kind, ms);
            }
        }
        *s = saved;
    }
    let _ = sp.db.set(db);
}

/// Records one time.
pub fn record(kind: SpeedKind, ms: u32) {
    let sp = speed();
    let snapshot = {
        let mut s = sp.samples.lock();
        if !s.push(kind, ms) {
            return;
        }
        s.clone()
    };
    tracing::info!("speed: {} {ms} ms", kind.label());
    if let Some(db) = sp.db.get()
        && let Err(e) = save(db, &snapshot)
    {
        tracing::debug!("speed: couldn't save: {e}");
    }
}

/// The times on this device, summed up.
pub fn report() -> SpeedReport {
    speed().samples.lock().report()
}

/// How many times of `kind` are kept.
pub fn count(kind: SpeedKind) -> usize {
    speed().samples.lock().list(kind).len()
}

#[tauri::command]
pub fn speed_report() -> SpeedReport {
    report()
}

/// The UI reports how long an album page took to show its songs.
#[tauri::command]
pub fn speed_mark(kind: SpeedKind, ms: u32) -> AppResult<()> {
    match kind {
        SpeedKind::AlbumOpen => {
            record(kind, ms);
            Ok(())
        }
        // First sound is the player's to measure.
        SpeedKind::FirstSound => Err(AppError::Internal("first sound is measured by the player".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_last_fifty() {
        let mut s = Samples::default();
        for ms in 0..60 {
            assert!(s.push(SpeedKind::FirstSound, ms));
        }
        assert_eq!(s.first_sound.len(), KEEP);
        assert_eq!(s.first_sound.front(), Some(&10));
        assert!(s.album_open.is_empty());
    }

    #[test]
    fn drops_a_time_from_a_phone_put_to_sleep() {
        let mut s = Samples::default();
        assert!(!s.push(SpeedKind::AlbumOpen, MAX_MS + 1));
        assert!(s.album_open.is_empty());
    }

    #[test]
    fn says_nothing_until_there_are_a_few() {
        let mut s = Samples::default();
        s.push(SpeedKind::FirstSound, 500);
        s.push(SpeedKind::FirstSound, 700);
        assert_eq!(s.report(), SpeedReport::default());
        s.push(SpeedKind::FirstSound, 600);
        let r = s.report().first_sound.unwrap();
        assert_eq!((r.typical_ms, r.slow_ms, r.count), (600, 700, 3));
    }

    #[test]
    fn typical_and_slow_are_the_median_and_one_in_ten() {
        let mut s = Samples::default();
        // 100..=1000 in a scrambled order, then one very slow one.
        for ms in [700, 100, 900, 300, 500, 1000, 200, 800, 400, 600, 5000] {
            s.push(SpeedKind::AlbumOpen, ms);
        }
        let r = s.report().album_open.unwrap();
        assert_eq!(r.typical_ms, 600);
        assert_eq!(r.slow_ms, 1000);
        assert_eq!(r.count, 11);
    }

    #[test]
    fn times_outlive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let db = DbHandle::open(dir.path().join("s.db")).unwrap();
        let mut s = Samples::default();
        for ms in [300, 400, 500] {
            s.push(SpeedKind::FirstSound, ms);
        }
        save(&db, &s).unwrap();
        assert_eq!(load(&db), s);
    }

    #[test]
    fn a_broken_saved_list_starts_over() {
        let dir = tempfile::tempdir().unwrap();
        let db = DbHandle::open(dir.path().join("s.db")).unwrap();
        db.write(|c| kv_set(c, KV_KEY, "not json")).unwrap();
        assert_eq!(load(&db), Samples::default());
    }

    #[test]
    fn the_ui_cannot_report_first_sound() {
        assert!(speed_mark(SpeedKind::FirstSound, 100).is_err());
    }
}
