//! iPhone glue for the Apple Watch app (see `apple_watch.rs`).
//!
//! The session with the watch is Swift (`PlatterWatchLink` in
//! src-tauri/ios/App/WatchLink.swift): it passes each request from the watch
//! to [`platter_watch_request`] and sends back the answer. This side tells
//! the watch what's playing through the same class, looked up by name, so a
//! build made without the watch app still runs.

use std::ffi::{CStr, CString, c_char};
use std::sync::OnceLock;
use std::time::Duration;

use objc2::msg_send;
use objc2::runtime::{AnyClass, Bool};
use objc2_foundation::{NSData, NSString};
use parking_lot::Mutex;
use tauri::{AppHandle, Listener, Manager, Wry};

use super::apple_watch::{self as w, Brief, Extra, Library, Pusher, Request};
use crate::audio::player::PlayerHandle;
use crate::carplay::{self, CarAction, Reach};
use crate::db::{ArtCache, DbHandle};
use crate::likes::Likes;
use crate::plex::PlexState;

static APP: OnceLock<AppHandle<Wry>> = OnceLock::new();

/// Longest a request from the watch waits on the player or the library.
const ANSWER_WITHIN: Duration = Duration::from_secs(8);

#[derive(Default)]
struct Now {
    brief: Brief,
    /// The track `liked` and `explicit` were looked up for.
    track: Option<String>,
    liked: bool,
    explicit: bool,
    hidden: bool,
    signed_out: bool,
    /// The player has sent an event since launch.
    heard: bool,
    pusher: Pusher,
    /// The cover last sent, by its key.
    cover_sent: Option<String>,
    library: Library,
}

static NOW: Mutex<Option<Now>> = Mutex::new(None);

fn with_now<T>(f: impl FnOnce(&mut Now) -> T) -> T {
    let mut g = NOW.lock();
    f(g.get_or_insert_with(Now::default))
}

fn link() -> Option<&'static AnyClass> {
    AnyClass::get(c"PlatterWatchLink")
}

/// Starts the session with the watch, before the app is set up, so a
/// request that opened Platter in the background is heard.
pub fn install() {
    let Some(class) = link() else { return };
    // SAFETY: our Swift class's one start method, no arguments.
    unsafe {
        let _: () = msg_send![class, start];
    }
}

/// Whether a watch with Platter on it is paired and the session is up.
pub(super) fn watch_here() -> bool {
    has_watch()
}

fn has_watch() -> bool {
    let Some(class) = link() else { return false };
    // SAFETY: a class property of our Swift class.
    let on: Bool = unsafe { msg_send![class, hasWatch] };
    on.as_bool()
}

/// The app is set up: follow the player.
pub fn attach(app: &AppHandle<Wry>) {
    let _ = APP.set(app.clone());
    if let Some(s) = app.try_state::<super::Switches>() {
        let mut rx = s.subscribe();
        with_now(|n| n.hidden = !rx.borrow().widget_song);
        tauri::async_runtime::spawn(async move {
            while rx.changed().await.is_ok() {
                let hidden = !rx.borrow().widget_song;
                with_now(|n| n.hidden = hidden);
                push();
            }
        });
    }
    let a = app.clone();
    app.listen_any(crate::audio::events::EV_STATE, move |e| {
        let Ok(b) = serde_json::from_str::<Brief>(e.payload()) else { return };
        took(&a, b, true);
    });
    // A queue restored at launch sends no event, so ask once.
    if let Some(player) = app.try_state::<PlayerHandle>().map(|p| p.inner().clone()) {
        let a = app.clone();
        tauri::async_runtime::spawn(async move {
            let Ok(s) = player.state().await else { return };
            let Some(b) = serde_json::to_value(&s).ok().and_then(|v| serde_json::from_value::<Brief>(v).ok()) else { return };
            took(&a, b, false);
        });
    }
    app.listen_any(crate::audio::events::EV_POSITION, move |e| {
        let Ok(p) = serde_json::from_str::<crate::audio::events::PositionPayload>(e.payload()) else { return };
        with_now(|n| {
            n.brief.position_ms = p.position_ms;
            if p.duration_ms > 0 {
                n.brief.duration_ms = p.duration_ms;
            }
        });
        push();
    });
    let a = app.clone();
    app.listen_any(crate::likes::EVENT_LIKES_CHANGED, move |_| {
        if let Some(id) = with_now(|n| n.track.clone()) {
            look_up(&a, id);
        }
    });
    for event in [crate::plex::types::EVENT_AUTH_CHANGED, crate::plex::types::EVENT_HEALTH_CHANGED] {
        let a = app.clone();
        app.listen_any(event, move |_| {
            let out = signed_out(&a);
            if with_now(|n| std::mem::replace(&mut n.signed_out, out) != out) {
                push();
            }
        });
    }
    let out = signed_out(app);
    with_now(|n| n.signed_out = out);
    super::apple_watch_keep_ios::attach(app);
}

/// What the player said. The answer asked for at launch (`from_event`
/// false) counts only while no event has come.
fn took(app: &AppHandle<Wry>, b: Brief, from_event: bool) {
    let id = b.track.as_ref().map(|t| t.id.clone());
    let new_track = with_now(|n| {
        if !from_event && n.heard {
            return None;
        }
        n.heard |= from_event;
        n.brief = b;
        let new = n.track != id;
        if new {
            n.track = id.clone();
            n.liked = false;
            n.explicit = false;
        }
        Some(new)
    });
    let Some(new_track) = new_track else { return };
    push();
    if new_track && let Some(id) = id {
        look_up(app, id);
    }
}

fn signed_out(app: &AppHandle<Wry>) -> bool {
    app.try_state::<PlexState>().is_some_and(|p| carplay::reach(&p.health(), p.saved_sign_in(), false) == Reach::SignedOut)
}

/// Looks up whether the playing song is liked and explicit.
fn look_up(app: &AppHandle<Wry>, id: String) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let liked = match app.try_state::<Likes>() {
            Some(l) => l.inner().clone().is_liked(&id).await.unwrap_or(false),
            None => false,
        };
        let db = app.state::<DbHandle>().inner().clone();
        let lookup = id.clone();
        let explicit = crate::explicit::enabled()
            && db.read_async(move |c| crate::explicit::track_explicit(c, &lookup)).await.unwrap_or(false);
        let still = with_now(|n| {
            let same = n.track.as_deref() == Some(id.as_str());
            if same {
                n.liked = liked;
                n.explicit = explicit;
            }
            same
        });
        if still {
            push();
        }
    });
}

fn wall_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn current() -> w::WatchState {
    with_now(|n| {
        let extra = Extra { liked: n.liked, explicit: n.explicit, hidden: n.hidden, signed_out: n.signed_out };
        w::state_of(&n.brief, &extra, wall_ms())
    })
}

/// Tells the watch what's playing, when that changed, and sends a new
/// cover once it's made.
fn push() {
    let state = current();
    if !with_now(|n| n.pusher.should_push(&state)) {
        return;
    }
    if !has_watch() {
        // Told again once a watch turns up.
        with_now(|n| n.pusher.reset());
        return;
    }
    send_state(&state);
    let key = state.cover_key.clone();
    // The phone drops the cover once the state moves off it, so a cover sent
    // before must be sent again when its song comes back.
    with_now(|n| {
        if n.cover_sent != key {
            n.cover_sent = None;
        }
    });
    let wants_cover = with_now(|n| key.is_some() && n.cover_sent != key);
    if let (true, Some(key), Some(app)) = (wants_cover, key, APP.get()) {
        let art = app.state::<ArtCache>().inner().clone();
        tauri::async_runtime::spawn(async move {
            let bytes = match art.get_or_fetch(&key, w::COVER_SIDE, w::COVER_SIDE).await {
                Ok(img) => img.bytes,
                Err(e) => {
                    tracing::debug!("watch: no cover: {e}");
                    return;
                }
            };
            let small = match tauri::async_runtime::spawn_blocking(move || w::watch_cover(&bytes)).await {
                Ok(Ok(b)) => b,
                Ok(Err(e)) => {
                    tracing::debug!("watch: cover not made: {e}");
                    return;
                }
                Err(_) => return,
            };
            // Only if the song still wants it.
            let send = with_now(|n| {
                let cur = n.pusher.last().and_then(|s| s.cover_key.clone());
                let ok = cur.as_deref() == Some(key.as_str());
                if ok {
                    n.cover_sent = Some(key.clone());
                }
                ok
            });
            if send {
                send_cover(&key, &small);
            }
        });
    }
}

fn send_state(state: &w::WatchState) {
    let Some(class) = link() else { return };
    let Ok(json) = serde_json::to_string(state) else { return };
    let json = NSString::from_str(&json);
    // SAFETY: our Swift class's class method taking one NSString.
    unsafe {
        let _: () = msg_send![class, pushState: &*json];
    }
}

fn send_cover(key: &str, jpeg: &[u8]) {
    let Some(class) = link() else { return };
    let key = NSString::from_str(key);
    let data = NSData::with_bytes(jpeg);
    // SAFETY: our Swift class's class method taking an NSData and an NSString.
    unsafe {
        let _: () = msg_send![class, pushCover: &*data, key: &*key];
    }
}

/// The session came up with a watch: it's told everything afresh.
#[unsafe(no_mangle)]
pub extern "C" fn platter_watch_reset() {
    with_now(|n| {
        n.pusher.reset();
        n.cover_sent = None;
    });
    if APP.get().is_some() {
        push();
        super::apple_watch_keep_ios::reset();
    }
}

/// A request from the watch, as JSON; the answer, as JSON, to be given back
/// with [`platter_watch_free`]. Called on the session's own queue, never the
/// main thread, so it may wait for the player.
///
/// # Safety
/// `json` is a NUL-terminated string or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn platter_watch_request(json: *const c_char) -> *mut c_char {
    let text = if json.is_null() {
        String::new()
    } else {
        // SAFETY: the caller passes a NUL-terminated string.
        unsafe { CStr::from_ptr(json) }.to_string_lossy().into_owned()
    };
    let answer = std::panic::catch_unwind(|| answer(&text)).unwrap_or_else(|_| w::error("Something went wrong on the iPhone."));
    CString::new(answer).unwrap_or_default().into_raw()
}

/// Frees an answer from [`platter_watch_request`].
///
/// # Safety
/// `s` came from `platter_watch_request` and is freed once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn platter_watch_free(s: *mut c_char) {
    if !s.is_null() {
        // SAFETY: made by CString::into_raw in platter_watch_request.
        drop(unsafe { CString::from_raw(s) });
    }
}

fn answer(text: &str) -> String {
    let req = match Request::parse(text) {
        Ok(r) => r,
        Err(e) => return w::error(&e),
    };
    // The plain buttons wait in the widgets' remote while the app starts.
    // The answer is empty: the watch already shows the press, and the
    // player's next event tells it how it went. ("starting" would make the
    // watch send the press again.)
    if let Some(code) = req.button() {
        super::widgets::REMOTE.lock().press(code);
        // A press that changed nothing sends no event: tell the watch
        // anyway in a moment, so it doesn't keep its guess.
        if APP.get().is_some() {
            tauri::async_runtime::spawn(async {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                with_now(|n| n.pusher.reset());
                push();
            });
        }
        return w::NOTHING.to_string();
    }
    let Some(app) = APP.get().cloned() else { return w::error(w::STARTING) };
    let run = async move {
        match req {
            Request::State => {
                with_now(|n| n.pusher.reset());
                Ok(state_json())
            }
            Request::Like => like(&app).await,
            Request::Queue => {
                let player = app.state::<PlayerHandle>().inner().clone();
                let s = player.state().await.map_err(|e| e.to_string())?;
                // With the song kept off the watch, so is what comes next.
                let rows = if with_now(|n| n.hidden) { Vec::new() } else { w::queue_rows(&s.queue) };
                Ok(w::queue_json(&rows))
            }
            Request::Jump { id } => {
                let player = app.state::<PlayerHandle>().inner().clone();
                player.queue_jump(id).await.map_err(|_| w::WONT_PLAY.to_string())?;
                Ok(state_json())
            }
            Request::Library => {
                let db = app.state::<DbHandle>().inner().clone();
                let liked_min = crate::settings::load(&db).liked_min_rating();
                let rev = with_now(|n| n.library.rev.wrapping_add(1));
                let lib = db.read_async(move |c| w::library(c, rev, liked_min)).await.map_err(|e| e.to_string())?;
                let json = w::library_json(&lib);
                with_now(|n| n.library = lib);
                Ok(json)
            }
            Request::Play { key } => {
                let action = with_now(|n| n.library.action(&key).cloned()).map_err(str::to_string)?;
                play(&app, action).await.map_err(|_| w::WONT_PLAY.to_string())?;
                Ok(state_json())
            }
            Request::Keep { key } => {
                let item = with_now(|n| n.library.keep(&key)).map_err(str::to_string)?;
                super::apple_watch_keep_ios::keep_item(&app, item).await
            }
            Request::Unkeep { kind, id } => super::apple_watch_keep_ios::unkeep_item(&app, kind, id).await,
            Request::Have { ids, rev } => {
                super::apple_watch_keep_ios::have(ids, rev);
                Ok(w::NOTHING.to_string())
            }
            Request::Played { plays } => super::apple_watch_keep_ios::played(&app, plays).await,
            Request::SetLike { id, liked } => super::apple_watch_keep_ios::set_like(&app, id, liked).await,
            Request::Toggle | Request::Next | Request::Previous => Ok(w::NOTHING.to_string()),
        }
    };
    let timed = tauri::async_runtime::block_on(async move { tokio::time::timeout(ANSWER_WITHIN, run).await });
    match timed {
        Ok(Ok(json)) => json,
        Ok(Err(e)) => w::error(&e),
        Err(_) => w::error("The iPhone took too long. Try again."),
    }
}

fn state_json() -> String {
    let s = current();
    with_now(|n| {
        n.pusher.should_push(&s);
    });
    serde_json::to_string(&s).unwrap_or_else(|_| w::error("no state"))
}

async fn like(app: &AppHandle<Wry>) -> Result<String, String> {
    let Some(likes) = app.try_state::<Likes>().map(|l| l.inner().clone()) else { return Err("Likes aren't ready yet.".into()) };
    let Some((track, liked)) = with_now(|n| n.track.clone().map(|t| (t, n.liked))) else {
        return Err("Nothing is playing.".into());
    };
    likes.set(vec![track.clone()], !liked).await.map_err(|_| "The like didn't go through.".to_string())?;
    with_now(|n| {
        if n.track.as_deref() == Some(track.as_str()) {
            n.liked = !liked;
        }
    });
    Ok(state_json())
}

async fn play(app: &AppHandle<Wry>, action: CarAction) -> crate::error::AppResult<()> {
    let player = app.state::<PlayerHandle>().inner().clone();
    match action {
        CarAction::ShuffleLibrary => {
            let db = app.state::<DbHandle>().inner().clone();
            let ctx = db.read_async(carplay::shuffle_library_context).await?;
            player.play_context_from(ctx, None, None, Some(true)).await
        }
        CarAction::Play(ctx) => player.play_context_from(ctx, None, None, None).await,
        CarAction::Shuffle(ctx) => player.play_context_from(ctx, None, None, Some(true)).await,
        CarAction::Start { context, shuffle } => player.play_context_from(context, None, None, shuffle.then_some(true)).await,
        _ => Ok(()),
    }
}
