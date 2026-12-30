//! Disk pre-cache: the next few tracks are downloaded whole into a
//! size-capped LRU directory so playback keeps going when the network drops.
//! Recency is the file's modified time (touched on every hit), so no index
//! file can get out of sync.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use parking_lot::Mutex;
use reqwest::StatusCode;
use reqwest::header::RANGE;
use tokio::io::AsyncWriteExt;
use tokio::runtime::Handle;
use tokio::sync::Notify;

use super::gate::{Permit, Priority, TransferGate};
use super::http::parse_total;
use super::source::{StreamSource, TrackResolver};
use crate::model::Track;

/// Stable cache key for a track's current file (the part key changes when the
/// file is replaced, so a stale copy is never used).
pub fn cache_key(track: &Track) -> String {
    // FNV-1a: tiny, stable across runs and platforms.
    let mut h: u64 = 0xcbf29ce484222325;
    for b in track.part_key.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    // The server tag stays readable (`<tag>_<key>`, see crate::sid).
    let id: String = crate::sid::file_part(&track.id)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .take(48)
        .collect();
    format!("{id}-{h:016x}")
}

/// Ends the key of a smaller version of a song.
pub const LOW: &str = ".low";

/// The qualities (kbps) smaller versions are kept in.
const LOW_STEPS: [u32; 4] = [128, 192, 256, 320];

fn low_step(kbps: u32) -> u32 {
    LOW_STEPS.into_iter().rev().find(|s| *s <= kbps).unwrap_or(LOW_STEPS[0])
}

/// The key of a smaller version (a quality limit away from home), kept
/// apart from the file so it never plays when the file itself could.
pub fn low_key(track: &Track, kbps: u32) -> String {
    format!("{}{LOW}{}", cache_key(track), low_step(kbps))
}

/// Every key a track can be kept under.
pub fn all_keys(track: &Track) -> impl Iterator<Item = String> {
    let file = cache_key(track);
    let low = LOW_STEPS.map(|s| format!("{file}{LOW}{s}"));
    std::iter::once(file).chain(low)
}

/// The cache key of the file a smaller version was made from.
pub fn file_key(key: &str) -> &str {
    key.rsplit_once(LOW).map_or(key, |(file, _)| file)
}

/// Whether a copy of `kbps` is as good as streaming would be now
/// ([`TrackResolver::reduced_now`]). Out of reach, it's the best there is.
pub fn good_enough(kbps: u32, now: Option<Option<u32>>) -> bool {
    match now {
        None => true,
        Some(None) => false,
        Some(Some(limit)) => kbps >= low_step(limit),
    }
}

/// Files cached before ids carried their server (`<key>-<hash>.audio`) get
/// the tag of the server they came from, so they still count as this
/// track's. Returns how many were renamed.
pub fn qualify_files(dir: &Path, tag: &str) -> usize {
    let mut n = 0;
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(stem) = name.strip_suffix(".audio") else { continue };
        let Some((id, hash)) = stem.rsplit_once('-') else { continue };
        if !crate::sid::is_plain_key(id) || hash.len() != 16 {
            continue;
        }
        if fs::rename(e.path(), dir.join(format!("{tag}_{id}-{hash}.audio"))).is_ok() {
            n += 1;
        }
    }
    n
}

pub struct DiskCache {
    dir: PathBuf,
    cap_bytes: u64,
    /// Keys that must not be evicted (current + upcoming).
    pinned: Mutex<HashSet<String>>,
    /// Keys held apart from playback's own pins (the two versions being
    /// compared), until released.
    held: Mutex<HashSet<String>>,
}

impl DiskCache {
    pub fn new(dir: impl Into<PathBuf>, cap_bytes: u64) -> std::io::Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        // Leftovers from an interrupted download.
        if let Ok(rd) = fs::read_dir(&dir) {
            for e in rd.flatten() {
                if e.path().extension().is_some_and(|x| x == "part") {
                    let _ = fs::remove_file(e.path());
                }
            }
        }
        Ok(Self {
            dir,
            cap_bytes,
            pinned: Mutex::new(HashSet::new()),
            held: Mutex::new(HashSet::new()),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}.audio"))
    }

    /// The cached file for `key`, touching it for LRU.
    pub fn get(&self, key: &str) -> Option<PathBuf> {
        let p = self.path(key);
        if p.is_file() {
            if let Ok(f) = fs::File::options().append(true).open(&p) {
                let _ = f.set_modified(SystemTime::now());
            }
            Some(p)
        } else {
            None
        }
    }

    pub fn contains(&self, key: &str) -> bool {
        self.path(key).is_file()
    }

    pub fn set_pinned(&self, keys: impl IntoIterator<Item = String>) {
        *self.pinned.lock() = keys.into_iter().collect();
    }

    /// Keeps these keys from eviction until [`DiskCache::release_held`],
    /// whatever playback pins meanwhile.
    pub fn hold(&self, keys: impl IntoIterator<Item = String>) {
        *self.held.lock() = keys.into_iter().collect();
    }

    pub fn release_held(&self) {
        self.held.lock().clear();
    }

    /// Stores a complete file and evicts old entries past the cap.
    pub fn insert_bytes(&self, key: &str, bytes: &[u8]) -> std::io::Result<()> {
        // Distinct from a pre-cache download's partial file for the same key.
        let tmp = self.dir.join(format!("{key}.ins.part"));
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, self.path(key))?;
        self.drop_low(key);
        self.evict();
        Ok(())
    }

    fn part_path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}.part"))
    }

    fn commit(&self, key: &str) -> std::io::Result<()> {
        fs::rename(self.part_path(key), self.path(key))?;
        self.drop_low(key);
        self.evict();
        Ok(())
    }

    /// The best smaller version kept of a track, and its quality (kbps).
    pub fn low_copy(&self, track: &Track) -> Option<(String, u32)> {
        LOW_STEPS.into_iter().rev().map(|s| (low_key(track, s), s)).find(|(k, _)| self.contains(k))
    }

    /// `key` is here: the versions smaller than it aren't needed.
    fn drop_low(&self, key: &str) {
        let file = file_key(key);
        let kbps = key[file.len()..].strip_prefix(LOW).and_then(|k| k.parse().ok()).unwrap_or(u32::MAX);
        for s in LOW_STEPS.into_iter().filter(|s| *s < kbps) {
            let _ = fs::remove_file(self.path(&format!("{file}{LOW}{s}")));
        }
    }

    /// Total bytes of complete entries.
    pub fn used_bytes(&self) -> u64 {
        self.entries().iter().map(|e| e.1).sum()
    }

    fn entries(&self) -> Vec<(PathBuf, u64, SystemTime, String)> {
        let mut v = Vec::new();
        if let Ok(rd) = fs::read_dir(&self.dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().is_none_or(|x| x != "audio") {
                    continue;
                }
                if let Ok(m) = e.metadata() {
                    let key = p
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    v.push((p, m.len(), m.modified().unwrap_or(SystemTime::UNIX_EPOCH), key));
                }
            }
        }
        v
    }

    /// Deletes least-recently-used, unpinned entries until under the cap.
    pub fn evict(&self) {
        let mut entries = self.entries();
        let mut used: u64 = entries.iter().map(|e| e.1).sum();
        if used <= self.cap_bytes {
            return;
        }
        entries.sort_by_key(|e| e.2);
        let pinned = self.pinned.lock().clone();
        let held = self.held.lock().clone();
        for (p, len, _, key) in entries {
            if used <= self.cap_bytes {
                break;
            }
            if pinned.contains(&key) || held.contains(&key) {
                continue;
            }
            if fs::remove_file(&p).is_ok() {
                used = used.saturating_sub(len);
            }
        }
    }
}

/// What the pre-cacher needs to know about the engine.
pub trait PrecacheHost: Send + Sync {
    /// True when the playing and preloaded streams are fully buffered (or
    /// paused with a full read-ahead window), so pre-caching won't compete.
    fn precache_allowed(&self) -> bool;
    /// The engine is already streaming this track (don't download it twice).
    fn is_streaming(&self, track: &Track) -> bool;
}

/// Downloads wanted tracks into the cache one at a time, in order, through
/// the transfer gate at the lowest priority. A preempted download keeps its
/// partial file and resumes by `Range`.
pub struct Precacher {
    want: Mutex<Vec<Track>>,
    wake: Arc<Notify>,
    /// Songs whose download failed: when each is tried again, and the wait
    /// after that.
    cooling: Mutex<HashMap<String, (Instant, Duration)>>,
}

/// The first wait after a failed download; each next one is twice as long.
const COOL_FIRST: Duration = Duration::from_secs(15);
const COOL_LONGEST: Duration = Duration::from_secs(5 * 60);

/// What the pre-cacher does next.
enum Step {
    Fetch(Box<Track>),
    /// Something is wanted but held back (playback's own transfers).
    Held,
    /// Only songs that failed are left: the first is tried again then.
    Later(Instant),
    /// Everything wanted is here.
    Done,
}

/// Collaborators of the pre-cache task.
struct Deps {
    cache: Arc<DiskCache>,
    resolver: Arc<dyn TrackResolver>,
    client: reqwest::Client,
    gate: Arc<TransferGate>,
    host: Option<Arc<dyn PrecacheHost>>,
}

impl Deps {
    fn allowed(&self) -> bool {
        self.host.as_ref().is_none_or(|h| h.precache_allowed())
    }
    fn streaming(&self, t: &Track) -> bool {
        self.host.as_ref().is_some_and(|h| h.is_streaming(t))
    }

    /// The song is here as well as it can be now: the file, or its smaller
    /// version while that's all the connection gives.
    async fn has(&self, t: &Track) -> bool {
        self.cache.contains(&cache_key(t))
            || match self.cache.low_copy(t) {
                Some((_, kbps)) => good_enough(kbps, self.resolver.reduced_now(t).await),
                None => false,
            }
    }
}

impl Precacher {
    pub fn spawn(
        handle: &Handle,
        cache: Arc<DiskCache>,
        resolver: Arc<dyn TrackResolver>,
        client: reqwest::Client,
        gate: Arc<TransferGate>,
        host: Option<Arc<dyn PrecacheHost>>,
    ) -> Arc<Self> {
        let me = Arc::new(Self {
            want: Mutex::new(Vec::new()),
            wake: Arc::new(Notify::new()),
            cooling: Mutex::new(HashMap::new()),
        });
        let deps = Deps {
            cache,
            resolver,
            client,
            gate,
            host,
        };
        let weak = Arc::downgrade(&me);
        let wake = me.wake.clone();
        handle.spawn(async move {
            loop {
                let notified = wake.notified();
                let Some(me) = weak.upgrade() else { return };
                match me.step(&deps).await {
                    Step::Fetch(t) => match download(&deps, &t, &me).await {
                        Ok(()) => {
                            me.cooling.lock().remove(&t.id);
                        }
                        Err(e) => {
                            tracing::debug!("precache {} failed: {e}", t.id);
                            me.cool(&t.id);
                        }
                    },
                    // Re-check periodically, since the engine's buffering
                    // state changes without telling us.
                    Step::Held => {
                        drop(me);
                        let _ = tokio::time::timeout(Duration::from_millis(200), notified).await;
                    }
                    Step::Later(at) => {
                        drop(me);
                        let _ = tokio::time::timeout_at(at.into(), notified).await;
                    }
                    // Sleep until the wish list changes.
                    Step::Done => {
                        drop(me);
                        notified.await;
                    }
                }
            }
        });
        me
    }

    async fn step(&self, deps: &Deps) -> Step {
        let want = self.want.lock().clone();
        let allowed = deps.allowed();
        let mut step = Step::Done;
        for t in want {
            if deps.has(&t).await {
                continue;
            }
            let cooling = self.cooling.lock().get(&t.id).map(|c| c.0).filter(|at| *at > Instant::now());
            step = match (cooling, step) {
                (Some(_), Step::Held) => Step::Held,
                (Some(at), Step::Later(first)) => Step::Later(at.min(first)),
                (Some(at), _) => Step::Later(at),
                (None, _) if allowed && !deps.streaming(&t) => return Step::Fetch(Box::new(t)),
                (None, _) => Step::Held,
            };
        }
        step
    }

    /// A download failed (a dead spot, most often): not again right away,
    /// but not given up either.
    fn cool(&self, id: &str) {
        let mut cooling = self.cooling.lock();
        let wait = cooling.get(id).map_or(COOL_FIRST, |c| c.1);
        cooling.insert(id.to_string(), (Instant::now() + wait, (wait * 2).min(COOL_LONGEST)));
    }

    /// Replaces the wish list (upcoming tracks, in priority order).
    pub fn set_wanted(&self, tracks: Vec<Track>) {
        self.cooling.lock().retain(|id, _| tracks.iter().any(|t| &t.id == id));
        *self.want.lock() = tracks;
        self.wake.notify_one();
    }

    fn still_wanted(&self, id: &str) -> bool {
        self.want.lock().iter().any(|t| t.id == id)
    }
}

impl Drop for Precacher {
    fn drop(&mut self) {
        // Wake the task so it notices the handle is gone and exits.
        self.wake.notify_one();
    }
}

/// How one download attempt ended.
enum Attempt {
    Done,
    /// Preempted: resume later by range.
    Yield,
    Failed(String),
}

async fn download(d: &Deps, track: &Track, pre: &Precacher) -> Result<(), String> {
    let keep = || pre.still_wanted(&track.id) && !d.streaming(track);
    let wait = || !d.allowed();
    let job = Job { keep: &keep, wait: &wait, progress: &|_, _| {} };
    fetch(&d.cache, d.resolver.as_ref(), &d.client, &d.gate, track, Priority::Precache, true, &job).await
}

/// What a whole-file fetch checks as it goes.
pub struct Job<'a> {
    /// False stops the fetch and drops its partial file.
    pub keep: &'a (dyn Fn() -> bool + Send + Sync),
    /// True holds the fetch back for now (playback's own transfers first).
    pub wait: &'a (dyn Fn() -> bool + Send + Sync),
    /// Bytes written so far and the file's size when known.
    pub progress: &'a (dyn Fn(u64, Option<u64>) + Send + Sync),
}

/// Downloads a track whole into the cache through the transfer gate, at
/// `prio`. A preempted fetch keeps its partial file and resumes by `Range`.
/// `low`: a smaller version will do while a quality limit applies (kept
/// apart from the file); otherwise the file itself is fetched regardless.
#[allow(clippy::too_many_arguments)]
pub async fn fetch(
    cache: &DiskCache,
    resolver: &dyn TrackResolver,
    client: &reqwest::Client,
    gate: &Arc<TransferGate>,
    track: &Track,
    prio: Priority,
    low: bool,
    job: &Job<'_>,
) -> Result<(), String> {
    let mut src = resolver.stream(track).await.map_err(|e| e.to_string())?;
    if src.reduced.is_some()
        && !low
        && let Some(file) = resolver.original(track).await
    {
        src = file.map_err(|e| e.to_string())?;
    }
    let key = src.reduced.map_or_else(|| cache_key(track), |kbps| low_key(track, kbps));
    let part = cache.part_path(&key);
    let prio = prio.cell();
    let mut failures = 0u32;
    let result = loop {
        if !(job.keep)() {
            break Err("no longer wanted".to_string());
        }
        if (job.wait)() {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        }
        let permit = gate.acquire(&prio).await;
        let a = attempt(client, &src, &part, job, &permit).await;
        drop(permit);
        match a {
            Attempt::Done => break Ok(()),
            Attempt::Yield => {}
            Attempt::Failed(e) => {
                failures += 1;
                if failures >= 3 {
                    break Err(e);
                }
                tokio::time::sleep(Duration::from_millis(250 * failures as u64)).await;
            }
        }
    };
    match result {
        Ok(()) => cache.commit(&key).map_err(|e| e.to_string()),
        Err(e) => {
            let _ = tokio::fs::remove_file(&part).await;
            Err(e)
        }
    }
}

/// One request, continuing the partial file from where it ends. Checks for
/// preemption only between chunks, so a file write is never cut short.
async fn attempt(client: &reqwest::Client, src: &StreamSource, part: &Path, job: &Job<'_>, permit: &Permit) -> Attempt {
    let have = tokio::fs::metadata(part).await.map(|m| m.len()).unwrap_or(0);
    let mut req = client.get(&src.url);
    for (k, v) in &src.headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let sent = tokio::select! {
        r = req.header(RANGE, format!("bytes={have}-")).send() => r,
        _ = permit.preempted() => return Attempt::Yield,
    };
    let mut resp = match sent {
        Ok(r) => r,
        Err(e) => return Attempt::Failed(e.without_url().to_string()),
    };
    let status = resp.status();
    if status == StatusCode::RANGE_NOT_SATISFIABLE && have > 0 {
        return Attempt::Done; // every byte is already here
    }
    if !status.is_success() {
        return Attempt::Failed(format!("http {}", status.as_u16()));
    }
    let total = parse_total(resp.headers()).or_else(|| resp.content_length());
    // 200 means the server ignored the range: start over.
    let append = status == StatusCode::PARTIAL_CONTENT;
    let file = if append {
        tokio::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(part)
            .await
    } else {
        tokio::fs::File::create(part).await
    };
    let mut f = match file {
        Ok(f) => f,
        Err(e) => return Attempt::Failed(e.to_string()),
    };
    let mut written = if append { have } else { 0 };
    loop {
        let next = tokio::select! {
            c = resp.chunk() => c,
            _ = permit.preempted() => {
                let _ = f.flush().await;
                return Attempt::Yield;
            }
        };
        match next {
            Ok(Some(chunk)) => {
                if let Err(e) = f.write_all(&chunk).await {
                    let _ = f.flush().await;
                    return Attempt::Failed(e.to_string());
                }
                written += chunk.len() as u64;
                (job.progress)(written, total);
                if !(job.keep)() {
                    let _ = f.flush().await;
                    return Attempt::Failed("no longer wanted".into());
                }
            }
            Ok(None) => break,
            Err(e) => {
                let _ = f.flush().await;
                return Attempt::Failed(e.without_url().to_string());
            }
        }
    }
    if let Err(e) = f.flush().await {
        return Attempt::Failed(e.to_string());
    }
    match total {
        Some(t) if written < t => Attempt::Failed("short body".into()),
        _ => Attempt::Done,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: &str, part: &str) -> Track {
        crate::audio::testutil::track(id, "a", part)
    }

    #[tokio::test]
    async fn precacher_parks_when_nothing_to_fetch() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::audio::testutil::TestServer::start().await;
        let resolver = crate::audio::testutil::FakeResolver::new(&server);
        let deps = Deps {
            cache: Arc::new(DiskCache::new(dir.path(), 1_000).unwrap()),
            resolver: resolver.clone(),
            client: crate::audio::http::http_client(),
            gate: TransferGate::new(),
            host: None,
        };
        let p = Precacher { want: Default::default(), wake: Default::default(), cooling: Default::default() };
        // Empty wish list: nothing to poll for.
        assert!(matches!(p.step(&deps).await, Step::Done));
        let (a, b) = (track("1", "/a"), track("2", "/b"));
        p.set_wanted(vec![a.clone(), b.clone()]);
        assert!(matches!(p.step(&deps).await, Step::Fetch(t) if t.id == "1"));
        // One that failed waits its turn; the next one goes on.
        p.cool("1");
        assert!(matches!(p.step(&deps).await, Step::Fetch(t) if t.id == "2"));
        deps.cache.insert_bytes(&cache_key(&b), &[0u8; 10]).unwrap();
        let Step::Later(first) = p.step(&deps).await else { panic!("tried again later, not dropped") };
        p.cool("1");
        let Step::Later(second) = p.step(&deps).await else { panic!() };
        assert!(second > first + Duration::from_secs(10), "a longer wait each time");
        // A smaller version is enough away from home, not back home.
        deps.cache.insert_bytes(&low_key(&a, 128), &[0u8; 10]).unwrap();
        resolver.capped.lock().insert("1".into());
        assert!(matches!(p.step(&deps).await, Step::Done));
        resolver.capped.lock().clear();
        assert!(matches!(p.step(&deps).await, Step::Later(_)));
        // The file replaces it. Everything wanted is on disk: park.
        deps.cache.insert_bytes(&cache_key(&a), &[0u8; 10]).unwrap();
        assert!(!deps.cache.contains(&low_key(&a, 128)));
        assert!(matches!(p.step(&deps).await, Step::Done));
    }

    #[test]
    fn a_smaller_copy_gives_way_to_a_better_one() {
        let dir = tempfile::tempdir().unwrap();
        let c = DiskCache::new(dir.path(), 1_000).unwrap();
        let t = track("1", "/a");
        // Kept during a weak signal.
        c.insert_bytes(&low_key(&t, 128), &[0u8; 10]).unwrap();
        assert_eq!(c.low_copy(&t), Some((low_key(&t, 128), 128)));
        assert!(good_enough(128, Some(Some(128))) && good_enough(128, None));
        // The signal is fine again: 320 can be had, or the file.
        assert!(!good_enough(128, Some(Some(320))) && !good_enough(320, Some(None)));
        c.insert_bytes(&low_key(&t, 320), &[0u8; 10]).unwrap();
        assert_eq!(c.low_copy(&t).unwrap().1, 320);
        assert!(!c.contains(&low_key(&t, 128)));
        // A smaller one coming late doesn't push it out.
        c.insert_bytes(&low_key(&t, 128), &[0u8; 10]).unwrap();
        assert_eq!(c.low_copy(&t).unwrap().1, 320);
        c.insert_bytes(&cache_key(&t), &[0u8; 10]).unwrap();
        assert_eq!(c.low_copy(&t), None);
        assert!(all_keys(&t).any(|k| k == low_key(&t, 256)) && file_key(&low_key(&t, 256)) == cache_key(&t));
    }

    #[test]
    fn key_changes_with_part() {
        assert_ne!(cache_key(&track("1", "/a")), cache_key(&track("1", "/b")));
        assert_eq!(cache_key(&track("1", "/a")), cache_key(&track("1", "/a")));
    }

    #[test]
    fn lru_evicts_oldest_unpinned() {
        let dir = tempfile::tempdir().unwrap();
        let c = DiskCache::new(dir.path(), 250).unwrap();
        c.insert_bytes("a", &[0u8; 100]).unwrap();
        let old = SystemTime::now() - std::time::Duration::from_secs(100);
        fs::File::options()
            .append(true)
            .open(c.path("a"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        c.insert_bytes("b", &[0u8; 100]).unwrap();
        fs::File::options()
            .append(true)
            .open(c.path("b"))
            .unwrap()
            .set_modified(old + std::time::Duration::from_secs(10))
            .unwrap();
        c.set_pinned(["a".to_string()]);
        c.insert_bytes("c", &[0u8; 100]).unwrap();
        // a is older but pinned, so b goes.
        assert!(c.contains("a"));
        assert!(!c.contains("b"));
        assert!(c.contains("c"));
        assert!(c.used_bytes() <= 250);
    }

    #[test]
    fn held_keys_outlast_playback_pins() {
        let dir = tempfile::tempdir().unwrap();
        let c = DiskCache::new(dir.path(), 250).unwrap();
        let old = SystemTime::now() - std::time::Duration::from_secs(100);
        for k in ["a", "b"] {
            c.insert_bytes(k, &[0u8; 100]).unwrap();
            fs::File::options().append(true).open(c.path(k)).unwrap().set_modified(old).unwrap();
        }
        c.hold(["a".to_string(), "b".to_string()]);
        // Playback pins something else; the held pair still stays.
        c.set_pinned(["c".to_string()]);
        c.insert_bytes("c", &[0u8; 100]).unwrap();
        assert!(c.contains("a") && c.contains("b") && c.contains("c"));
        c.release_held();
        c.insert_bytes("d", &[0u8; 10]).unwrap();
        assert!(c.used_bytes() <= 250, "back to normal turnover once released");
    }
}
