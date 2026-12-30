//! What Platter tells Siri ahead of time, so "play Road Trip" works more
//! often without "on Platter" at the end: that you allow Siri to use it, the
//! names of your playlists and artists, how much music is here, and what you
//! play (Siri and the lock screen suggest it again, and learn which app you
//! mean).
//!
//! The iPhone's own Settings has the switches for this (Siri, under
//! Platter). A private session tells Siri nothing.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use block2::{DynBlock, RcBlock};
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::{NSArray, NSError, NSNumber, NSString};
use parking_lot::Mutex;
use tauri::{AppHandle, Listener, Manager, Wry};

use super::Reach;
use super::siri::{self, Vocabulary};
use crate::audio::source::{ContextKind, PlayContext};
use crate::db::DbHandle;

/// `INSiriAuthorizationStatus`: nobody has answered yet.
const NOT_ASKED: isize = 0;
/// `INVocabularyStringType`: playlist titles and artist names.
const WORDS_PLAYLISTS: isize = 700;
const WORDS_ARTISTS: isize = 701;
/// `INPlaybackQueueLocation`: now.
const QUEUE_NOW: isize = 1;

/// What Siri was last told, so it's only told again when it changed.
static TOLD: Mutex<Option<(Vocabulary, i64)>> = Mutex::new(None);
/// The last thing donated as played.
static PLAYED: Mutex<Option<String>> = Mutex::new(None);
/// The permission was looked at during this run.
static ASKED: AtomicBool = AtomicBool::new(false);
/// Library changes come in bursts; only the last of one is acted on.
static CHANGES: AtomicU64 = AtomicU64::new(0);

/// Runs calls that throw when the system refuses (no Siri entitlement in a
/// development build, say). Refused is only logged.
fn guarded<T>(what: &str, f: impl FnOnce() -> T) -> Option<T> {
    match objc2::exception::catch(std::panic::AssertUnwindSafe(f)) {
        Ok(v) => Some(v),
        Err(e) => {
            tracing::warn!("Siri: {what} was refused: {e:?}");
            None
        }
    }
}

pub fn attach(app: &AppHandle<Wry>) {
    for event in ["library://changed", "mixes://changed"] {
        let a = app.clone();
        app.listen_any(event, move |_| tell_soon(&a));
    }
    let a = app.clone();
    app.listen_any(crate::plex::types::EVENT_AUTH_CHANGED, move |_| {
        if super::ios::signed_out(&a) {
            forget();
            // Another server's music, if there is one.
            tell_soon(&a);
        }
    });
    tell_soon(app);
}

/// Whether Siri is told anything now: not in a private session, and not
/// when signed out (the library's copy stays on the phone then). Reads the
/// settings: off the main thread.
fn may_tell(app: &AppHandle<Wry>) -> bool {
    super::ios::reach(app) != Reach::SignedOut && !crate::settings::load(&app.state::<DbHandle>()).private_session
}

/// Tells Siri the names and the size of the library, a moment after the
/// last change.
fn tell_soon(app: &AppHandle<Wry>) {
    let n = CHANGES.fetch_add(1, Ordering::SeqCst) + 1;
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        if CHANGES.load(Ordering::SeqCst) != n || !may_tell(&app) {
            return;
        }
        let db = app.state::<DbHandle>().inner().clone();
        let read = db.read_async(|c| Ok((siri::vocabulary(c)?, c.query_row("SELECT count(*) FROM tracks", [], |r| r.get::<_, i64>(0))?)));
        match read.await {
            Ok(now) => tell(now),
            Err(e) => tracing::warn!("Siri: the library's names weren't read: {e}"),
        }
    });
}

fn tell(now: (Vocabulary, i64)) {
    let mut told = TOLD.lock();
    if told.as_ref() == Some(&now) || (told.is_none() && now.1 == 0) {
        return;
    }
    let (words, songs) = &now;
    guarded("names", || {
        // SAFETY: INVocabulary's shared object takes an ordered set of
        // strings; safe from any thread.
        unsafe {
            let (Some(vocabulary), Some(set)) = (AnyClass::get(c"INVocabulary"), AnyClass::get(c"NSOrderedSet")) else { return };
            let shared: Option<Retained<AnyObject>> = msg_send![vocabulary, sharedVocabulary];
            let Some(shared) = shared else { return };
            for (names, kind) in [(&words.playlists, WORDS_PLAYLISTS), (&words.artists, WORDS_ARTISTS)] {
                let names: Vec<Retained<NSString>> = names.iter().map(|n| NSString::from_str(n)).collect();
                let names: Option<Retained<AnyObject>> = msg_send![set, orderedSetWithArray: &*NSArray::from_retained_slice(&names)];
                if let Some(names) = names {
                    let _: () = msg_send![&*shared, setVocabularyStrings: &*names, ofType: kind];
                }
            }
        }
    });
    guarded("the size of the library", || {
        // SAFETY: a new INMediaUserContext, its documented setter and
        // INUserContext's becomeCurrent.
        unsafe {
            let Some(class) = AnyClass::get(c"INMediaUserContext") else { return };
            let context: Retained<AnyObject> = msg_send![class, new];
            let _: () = msg_send![&*context, setNumberOfLibraryItems: &*NSNumber::numberWithLongLong(*songs)];
            let _: () = msg_send![&*context, becomeCurrent];
        }
    });
    tracing::info!(playlists = words.playlists.len(), artists = words.artists.len(), songs, "Siri knows the library");
    *told = Some(now);
}

/// Signed out: Siri forgets the names and what was played, now and before.
fn forget() {
    *TOLD.lock() = None;
    *PLAYED.lock() = None;
    guarded("forgetting", || {
        // SAFETY: documented calls with no arguments, or a nil completion.
        unsafe {
            if let Some(vocabulary) = AnyClass::get(c"INVocabulary") {
                let shared: Option<Retained<AnyObject>> = msg_send![vocabulary, sharedVocabulary];
                if let Some(shared) = shared {
                    let _: () = msg_send![&*shared, removeAllVocabularyStrings];
                }
            }
            if let Some(interaction) = AnyClass::get(c"INInteraction") {
                let none: Option<&DynBlock<dyn Fn(*mut NSError)>> = None;
                let _: () = msg_send![interaction, deleteAllInteractionsWithCompletion: none];
            }
        }
    });
}

/// Something is playing: the first time, asks to be used with Siri; each new
/// album, playlist, artist, mix or station is told to Siri as played.
pub fn playing(app: &AppHandle<Wry>, context: Option<&(ContextKind, String)>, shuffle: bool) {
    if !ASKED.load(Ordering::SeqCst) {
        let a = app.clone();
        let _ = app.run_on_main_thread(move || ask_once(&a));
    }
    let Some((kind, id)) = context else { return };
    let ctx = PlayContext { kind: *kind, id: Some(id.clone()), track_ids: None };
    let Some(key) = siri::key_of(&ctx, None) else { return };
    {
        let mut played = PLAYED.lock();
        if played.as_ref() == Some(&key) {
            return;
        }
        *played = Some(key.clone());
    }
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if !may_tell(&app) {
            // Told if it's still playing once the private session ends.
            PLAYED.lock().take_if(|p| *p == key);
            return;
        }
        let db = app.state::<DbHandle>();
        if let Ok(Some(title)) = db.read(|c| siri::title_of(c, &ctx)) {
            objc2::rc::autoreleasepool(|_| donate(&key, &title, ctx.kind, shuffle));
        }
    });
}

/// Tells Siri this was played, as the request that would play it.
fn donate(key: &str, title: &str, kind: ContextKind, shuffle: bool) {
    guarded("what was played", || {
        let Some(item) = super::siri_ios::media_item(Some(key), title, super::siri_ios::item_type(kind)) else { return };
        // SAFETY: INPlayMediaIntent's and INInteraction's documented
        // initialisers, with nil where they allow it.
        unsafe {
            let (Some(intent), Some(interaction)) = (AnyClass::get(c"INPlayMediaIntent"), AnyClass::get(c"INInteraction")) else { return };
            let alloc: *mut AnyObject = msg_send![intent, alloc];
            let intent: *mut AnyObject = msg_send![
                alloc,
                initWithMediaItems: std::ptr::null::<NSArray<AnyObject>>(),
                mediaContainer: &*item,
                playShuffled: &*NSNumber::numberWithBool(shuffle),
                playbackRepeatMode: 0isize,
                resumePlayback: std::ptr::null::<NSNumber>(),
                playbackQueueLocation: QUEUE_NOW,
                playbackSpeed: std::ptr::null::<NSNumber>(),
                mediaSearch: std::ptr::null::<AnyObject>()
            ];
            let Some(intent) = Retained::from_raw(intent) else { return };
            let alloc: *mut AnyObject = msg_send![interaction, alloc];
            let done: *mut AnyObject = msg_send![alloc, initWithIntent: &*intent, response: std::ptr::null::<AnyObject>()];
            let Some(done) = Retained::from_raw(done) else { return };
            let none: Option<&DynBlock<dyn Fn(*mut NSError)>> = None;
            let _: () = msg_send![&*done, donateInteractionWithCompletion: none];
        }
    });
}

/// Asks once whether Siri may be used with Platter: Siri only takes
/// requests for apps that asked. It waits for the first song played with
/// Platter on the phone's screen, so it never shows over sign-in or while
/// driving. Main thread.
fn ask_once(app: &AppHandle<Wry>) {
    if super::ios::connected() || !on_screen() || ASKED.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    guarded("asking to use Siri", move || {
        // SAFETY: documented class methods; the request needs the usage text
        // in Info.plist, so without it nothing is asked.
        unsafe {
            let (Some(bundle), Some(preferences)) = (AnyClass::get(c"NSBundle"), AnyClass::get(c"INPreferences")) else { return };
            let main: Retained<AnyObject> = msg_send![bundle, mainBundle];
            let why: *mut AnyObject = msg_send![&*main, objectForInfoDictionaryKey: &*NSString::from_str("NSSiriUsageDescription")];
            let status: isize = msg_send![preferences, siriAuthorizationStatus];
            if why.is_null() || status != NOT_ASKED {
                tracing::info!(status, "Siri: permission");
                return;
            }
            let answered = RcBlock::new(move |status: isize| {
                tracing::info!(status, "Siri: permission answered");
                // Names given before the answer may not have been taken.
                *TOLD.lock() = None;
                tell_soon(&app);
            });
            let _: () = msg_send![preferences, requestSiriAuthorization: &*answered];
        }
    });
}

/// Platter is what's on the phone's screen (`UIApplicationStateActive`).
fn on_screen() -> bool {
    let Some(class) = AnyClass::get(c"UIApplication") else { return false };
    // SAFETY: the shared application's state, on the main thread.
    unsafe {
        let shared: Option<Retained<AnyObject>> = msg_send![class, sharedApplication];
        shared.is_some_and(|a| {
            let state: isize = msg_send![&*a, applicationState];
            state == 0
        })
    }
}
