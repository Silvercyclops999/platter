//! The car's screen: Apple's templates filled from [`super`]'s lists.
//!
//! CarPlay connects its own scene. Tauri's window layer hands every scene to
//! its own delegate, so [`install`] (run before the app starts) points the
//! CarPlay scene's configuration at [`CarDelegate`] instead. The lists need
//! the library, which exists once the app has set up; a car that connects
//! sooner sees "Loading" until [`attach`] fills the tabs.
//!
//! The tabs are kept once built and changed in place as the library, the
//! signal or the playing song changes, so whoever is looking at one, or is
//! a few lists in, stays where they are.
//!
//! Now Playing gets shuffle, repeat and a heart, and its Up next button
//! lists the queue. Cars on iOS 27 get a search in the Library tab.

use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::sync::OnceLock;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, ProtocolObject, Sel};
use objc2::{AnyThread, ClassType, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_car_play::{
    CPAlertAction, CPAlertActionStyle, CPAlertTemplate, CPInterfaceController, CPLimitableUserInterface, CPListImageRowItem, CPListImageRowItemRowElement, CPListItem, CPListItemAccessoryType, CPListSection, CPListTemplate, CPListTemplateItem,
    CPNowPlayingButton, CPNowPlayingImageButton, CPNowPlayingRepeatButton, CPNowPlayingShuffleButton,
    CPNowPlayingTemplate, CPNowPlayingTemplateObserver, CPSearchTemplate, CPSearchTemplateDelegate, CPSelectableListItem,
    CPSessionConfiguration, CPSessionConfigurationDelegate, CPTabBarTemplate, CPTemplate,
    CPTemplateApplicationScene, CPTemplateApplicationSceneDelegate, CPTemplateApplicationSceneSessionRoleApplication,
};
use objc2_foundation::{NSArray, NSData, NSError, NSObject, NSObjectProtocol, NSString};
use objc2_ui_kit::{UIScene, UISceneConnectionOptions, UISceneDelegate, UISceneSession};
use tauri::{AppHandle, Listener, Manager, Wry};

use super::{
    CarAction, CarItem, CarList, CarRow, CarSection, Connect, ExplicitRows, Kept, NowKey, Offline, OnConnect, Playing, RadioPicks, Reach, Tab,
    View,
};
use crate::audio::events::PlayerStatus;
use crate::audio::player::PlayerHandle;
use crate::audio::queue::Repeat;
use crate::audio::source::{ContextKind, PlayContext};
use crate::backend::Backends;
use crate::backend::registry::BackendKind;
use crate::db::DbHandle;
use crate::db::artcache::ArtCache;
use crate::likes::Likes;
use crate::plex::PlexState;
use crate::settings::SettingsState;

std::arch::global_asm!(".linker_option \"-framework\", \"CarPlay\"");

static APP: OnceLock<AppHandle<Wry>> = OnceLock::new();

thread_local! {
    /// The car's interface while it is connected (main thread only).
    static CAR: RefCell<Option<Retained<CPInterfaceController>>> = const { RefCell::new(None) };
    /// What the tabs were last built for, so a change rebuilds them.
    static REACH: Cell<Option<Reach>> = const { Cell::new(None) };
    /// The tabs showing, and what's in them.
    static TABS: RefCell<Option<Tabs>> = const { RefCell::new(None) };
    /// What the car limits while driving, once a car connected.
    static LIMITS: RefCell<Option<Limits>> = const { RefCell::new(None) };
    /// The search, once opened.
    static SEARCH: RefCell<Option<Search>> = const { RefCell::new(None) };
    /// Now Playing's buttons and Up next observer, once set up.
    static NOW: RefCell<Option<NowButtons>> = const { RefCell::new(None) };
}

/// The four tabs' lists, and what they were last filled with.
struct Tabs {
    home: Retained<CPListTemplate>,
    library: Retained<CPListTemplate>,
    downloaded: Retained<CPListTemplate>,
    radio: Retained<CPListTemplate>,
    data: TabData,
    marks: ExplicitRows,
}

/// The car's limits, and who hears about their changes (kept alive here:
/// the configuration doesn't own its delegate).
struct Limits {
    session: Retained<CPSessionConfiguration>,
    _delegate: Retained<LimitsDelegate>,
}

/// The search showing: its rows, for the one picked.
struct Search {
    /// Kept alive here: the template doesn't own its delegate.
    _delegate: Retained<SearchDelegate>,
    query: String,
    rows: Vec<(Retained<CPListItem>, CarItem)>,
}

struct NowButtons {
    shuffle: Retained<CPNowPlayingShuffleButton>,
    repeat: Retained<CPNowPlayingRepeatButton>,
    like: Retained<CPNowPlayingImageButton>,
    /// Kept alive here: the template doesn't own its observers.
    _observer: Retained<UpNextObserver>,
}

/// What the buttons show: the playing song (and whether it's liked),
/// shuffle and repeat.
#[derive(Debug, Clone, Default, PartialEq)]
struct Shown {
    track: Option<String>,
    liked: bool,
    shuffle: bool,
    repeat: Repeat,
}

static SHOWN: parking_lot::Mutex<Option<Shown>> = parking_lot::const_mutex(None);
/// The playing song, for the Radio tab.
static PLAYING: parking_lot::Mutex<Option<Playing>> = parking_lot::const_mutex(None);
/// This drive's albums on the Radio tab, and whether they were picked with
/// no signal.
static PICKS: parking_lot::Mutex<Option<(RadioPicks, bool)>> = parking_lot::const_mutex(None);

/// When the car last left during this run, on both clocks, to tell a blink
/// from a new drive ([`super::since_left`]).
static LAST_LEFT: parking_lot::Mutex<Option<(std::time::Instant, std::time::SystemTime)>> = parking_lot::const_mutex(None);
/// Resume was looked at for this connection: didConnect and attach can both
/// ask, and only the first counts.
static RESUMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "PlatterCarPlayDelegate"]
    #[thread_kind = MainThreadOnly]
    pub struct CarDelegate;

    unsafe impl NSObjectProtocol for CarDelegate {}
    #[allow(non_snake_case)]
    unsafe impl UISceneDelegate for CarDelegate {
        // A car can launch Platter with no phone screen at all. tao starts
        // the app (Tauri's setup, so the library and the player) only when
        // the first scene connects, and it counts the scene through its own
        // delegate; this scene is ours, so it's handed on, or the car would
        // sit on "Loading…" until something brought the phone's window up.
        #[unsafe(method(scene:willConnectToSession:options:))]
        fn scene_willConnectToSession_options(
            &self,
            scene: &UIScene,
            session: &UISceneSession,
            options: &UISceneConnectionOptions,
        ) {
            start_app_from_car(scene, session, options);
        }
    }

    #[allow(non_snake_case)]
    unsafe impl CPTemplateApplicationSceneDelegate for CarDelegate {
        #[unsafe(method(templateApplicationScene:didConnectInterfaceController:))]
        fn templateApplicationScene_didConnectInterfaceController(
            &self,
            _scene: &CPTemplateApplicationScene,
            controller: &CPInterfaceController,
        ) {
            tracing::info!("CarPlay connected");
            // A new car screen: nothing from the last one is on it.
            left_the_car();
            CAR.with(|c| *c.borrow_mut() = Some(controller.retain()));
            watch_limits();
            *PICKS.lock() = None;
            show_tabs();
            resume_on_connect();
        }

        #[unsafe(method(templateApplicationScene:didDisconnectInterfaceController:))]
        fn templateApplicationScene_didDisconnectInterfaceController(
            &self,
            _scene: &CPTemplateApplicationScene,
            _controller: &CPInterfaceController,
        ) {
            tracing::info!("CarPlay disconnected");
            CAR.with(|c| *c.borrow_mut() = None);
            left_the_car();
            *LAST_LEFT.lock() = Some((std::time::Instant::now(), std::time::SystemTime::now()));
            RESUMED.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }
);

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "PlatterCarPlayUpNext"]
    #[thread_kind = MainThreadOnly]
    struct UpNextObserver;

    unsafe impl NSObjectProtocol for UpNextObserver {}

    #[allow(non_snake_case)]
    unsafe impl CPNowPlayingTemplateObserver for UpNextObserver {
        #[unsafe(method(nowPlayingTemplateUpNextButtonTapped:))]
        fn nowPlayingTemplateUpNextButtonTapped(&self, _template: &CPNowPlayingTemplate) {
            show_up_next();
        }

        #[unsafe(method(nowPlayingTemplateAlbumArtistButtonTapped:))]
        fn nowPlayingTemplateAlbumArtistButtonTapped(&self, _template: &CPNowPlayingTemplate) {
            show_now_album();
        }
    }
);

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "PlatterCarPlayLimits"]
    #[thread_kind = MainThreadOnly]
    struct LimitsDelegate;

    unsafe impl NSObjectProtocol for LimitsDelegate {}

    #[allow(non_snake_case)]
    unsafe impl CPSessionConfigurationDelegate for LimitsDelegate {
        // Driving off or stopping: the tabs are laid out again for the rows
        // the car shows now.
        #[unsafe(method(sessionConfiguration:limitedUserInterfacesChanged:))]
        fn sessionConfiguration_limitedUserInterfacesChanged(&self, _session: &CPSessionConfiguration, limits: CPLimitableUserInterface) {
            tracing::info!(?limits, "CarPlay limits changed");
            show_tabs();
        }
    }
);

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "PlatterCarPlaySearch"]
    #[thread_kind = MainThreadOnly]
    struct SearchDelegate;

    unsafe impl NSObjectProtocol for SearchDelegate {}

    #[allow(non_snake_case)]
    unsafe impl CPSearchTemplateDelegate for SearchDelegate {
        #[unsafe(method(searchTemplate:updatedSearchText:completionHandler:))]
        fn searchTemplate_updatedSearchText_completionHandler(
            &self,
            _template: &CPSearchTemplate,
            text: &NSString,
            done: &block2::DynBlock<dyn Fn(NonNull<NSArray<CPListItem>>)>,
        ) {
            search_for(text.to_string(), done);
        }

        #[unsafe(method(searchTemplate:selectedResult:completionHandler:))]
        fn searchTemplate_selectedResult_completionHandler(
            &self,
            _template: &CPSearchTemplate,
            item: &CPListItem,
            done: &block2::DynBlock<dyn Fn()>,
        ) {
            let action = SEARCH.with(|s| {
                let s = s.borrow();
                let rows = &s.as_ref()?.rows;
                rows.iter().find(|(r, _)| std::ptr::eq(&**r, item)).map(|(_, i)| i.action.clone())
            });
            done.call(());
            if let Some(a) = action {
                picked(&a);
            }
        }

        // The keyboard's search button: the results as a list, without the
        // keyboard over them.
        #[unsafe(method(searchTemplateSearchButtonPressed:))]
        fn searchTemplateSearchButtonPressed(&self, _template: &CPSearchTemplate) {
            show_found();
        }
    }
);

/// Lets tao see the car's scene connect, so the app starts up (tao starts
/// it on the first scene of any kind and attaches windows only to window
/// scenes). Once started, it does nothing.
fn start_app_from_car(scene: &UIScene, session: &UISceneSession, options: &UISceneConnectionOptions) {
    let Some(tao) = AnyClass::get(c"TaoSceneDelegate") else {
        tracing::warn!("CarPlay: no TaoSceneDelegate to start the app with");
        return;
    };
    // SAFETY: tao's scene delegate holds no state; its willConnect takes
    // any UIScene and only does window work for window scenes. Main thread.
    unsafe {
        let delegate: Retained<AnyObject> = msg_send![tao, new];
        let _: () = msg_send![&*delegate, scene: scene, willConnectToSession: session, options: options];
    }
}

/// The original `-[UISceneConfiguration setDelegateClass:]`.
static SET_DELEGATE_CLASS: OnceLock<Imp> = OnceLock::new();

/// `setDelegateClass:` that keeps CarPlay scenes on [`CarDelegate`].
extern "C-unwind" fn set_delegate_class(this: *mut AnyObject, cmd: Sel, class: *const AnyClass) {
    // SAFETY: `this` is a UISceneConfiguration; its role is an NSString.
    let class = unsafe {
        let role: *mut NSString = msg_send![this, role];
        let car = !role.is_null() && (*role).isEqualToString(CPTemplateApplicationSceneSessionRoleApplication);
        if car { CarDelegate::class() as *const AnyClass } else { class }
    };
    // The phone's own screen: links that launch the app reach it too.
    crate::platform::ios_launch_link::on_scene_delegate_class(class);
    if let Some(original) = SET_DELEGATE_CLASS.get() {
        // SAFETY: the original has this exact signature.
        unsafe {
            let f: extern "C-unwind" fn(*mut AnyObject, Sel, *const AnyClass) = std::mem::transmute(*original);
            f(this, cmd, class);
        }
    }
}

/// Runs before the app starts, so a car that is already connected (or
/// launches Platter) is routed here from the first scene.
pub fn install() {
    super::siri_ios::install_early();
    let _ = CarDelegate::class();
    let Some(config) = AnyClass::get(c"UISceneConfiguration") else { return };
    // SAFETY: swaps one setter for a function of the same shape that calls
    // the original; done once, before any scene connects.
    unsafe {
        let ours: Imp = std::mem::transmute(
            set_delegate_class as extern "C-unwind" fn(*mut AnyObject, Sel, *const AnyClass),
        );
        if let Some(original) = objc2::ffi::class_replaceMethod(
            config as *const AnyClass as *mut AnyClass,
            sel!(setDelegateClass:),
            ours,
            c"v@:#".as_ptr(),
        ) {
            let _ = SET_DELEGATE_CLASS.set(original);
        }
    }
}

/// The app is set up: the lists can be read. A car already connected gets
/// its tabs filled.
pub fn attach(app: &AppHandle<Wry>) {
    let _ = APP.set(app.clone());
    super::siri_ios::attach(app);
    // A car that connected before the app was set up couldn't resume yet.
    let _ = app.run_on_main_thread(|| {
        show_tabs();
        if CAR.with(|c| c.borrow().is_some()) {
            resume_on_connect();
        }
    });
    // Signing in or out, or the server coming and going, changes what the
    // tabs can show.
    for event in [crate::plex::types::EVENT_AUTH_CHANGED, crate::plex::types::EVENT_HEALTH_CHANGED] {
        let a = app.clone();
        app.listen_any(event, move |_| {
            let _ = a.run_on_main_thread(|| {
                if APP.get().map(reach) != REACH.with(Cell::get) {
                    show_tabs();
                }
            });
        });
    }
    // New music, playlists, mixes or downloads.
    for event in ["library://changed", "mixes://changed", crate::downloads::commands::EV_CHANGED] {
        let a = app.clone();
        app.listen_any(event, move |_| refresh_soon(&a));
    }
    let a = app.clone();
    app.listen_any(crate::audio::events::EV_STATE, move |e| {
        let Ok(s) = serde_json::from_str::<Brief>(e.payload()) else { return };
        playing_changed(&a, s);
    });
    let a = app.clone();
    app.listen_any(crate::likes::EVENT_LIKES_CHANGED, move |_| {
        let track = SHOWN.lock().as_ref().and_then(|s| s.track.clone());
        refresh_like(&a, track);
    });
}

/// Whether a car is connected (main thread).
pub(super) fn connected() -> bool {
    CAR.with(|c| c.borrow().is_some())
}

/// Forgets what was on a car's screen (main thread).
fn left_the_car() {
    TABS.with(|t| *t.borrow_mut() = None);
    SEARCH.with(|s| *s.borrow_mut() = None);
    REACH.with(|r| r.set(None));
    COVER_ROWS.with(|m| m.borrow_mut().clear());
    MARKABLE.with(|m| m.borrow_mut().clear());
}

/// The tabs are read again a moment from now; changes meanwhile are in that
/// same read. Changes come in bursts (a scan, songs downloading).
fn refresh_soon(app: &AppHandle<Wry>) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static WAITING: AtomicBool = AtomicBool::new(false);
    if WAITING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        WAITING.store(false, Ordering::SeqCst);
        // Does nothing with no car connected.
        let _ = app.run_on_main_thread(show_tabs);
    });
}

/// Starts listening to what the car limits while driving (main thread).
fn watch_limits() {
    if LIMITS.with(|l| l.borrow().is_some()) {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else { return };
    let delegate: Retained<LimitsDelegate> = {
        let this = LimitsDelegate::alloc(mtm).set_ivars(());
        // SAFETY: NSObject's init on our own subclass.
        unsafe { msg_send![super(this), init] }
    };
    // SAFETY: the documented initialiser, on the main thread; the delegate
    // is kept with it.
    let session = unsafe { CPSessionConfiguration::initWithDelegate(CPSessionConfiguration::alloc(), ProtocolObject::from_ref(&*delegate)) };
    LIMITS.with(|l| *l.borrow_mut() = Some(Limits { session, _delegate: delegate }));
}

/// The parts of the player's state the buttons and the playing marks show.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Brief {
    status: PlayerStatus,
    track: Option<BriefTrack>,
    shuffle: bool,
    repeat: Repeat,
    #[serde(default)]
    queue: BriefQueue,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct BriefTrack {
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    album_id: String,
    #[serde(default)]
    artist_id: String,
    #[serde(default)]
    artist_title: String,
}

#[derive(serde::Deserialize, Default)]
struct BriefQueue {
    #[serde(default)]
    context: Option<BriefContext>,
}

#[derive(serde::Deserialize)]
struct BriefContext {
    kind: ContextKind,
    id: Option<String>,
}

/// Rows on the car's screen that could be playing, to mark as it changes.
/// Capped: lists opened long ago drop off the front.
const MARKED_MAX: usize = 800;

/// A row that could be playing, and the tab it's on (None: a list opened
/// from one).
struct Markable {
    tab: Option<Tab>,
    row: Retained<CPListItem>,
    item: CarItem,
}

thread_local! {
    /// The tab whose rows are being built; None for an opened list.
    static BUILDING: Cell<Option<Tab>> = const { Cell::new(None) };
    static MARKABLE: RefCell<std::collections::VecDeque<Markable>> = const { RefCell::new(std::collections::VecDeque::new()) };
    static NOW_KEY: RefCell<NowKey> = RefCell::new(NowKey::default());
    /// Rows to give the explicit mark as the next list is built (read off
    /// the main thread with it; rows already shown keep theirs).
    static EXPLICIT: RefCell<ExplicitRows> = RefCell::new(ExplicitRows::default());
}

/// Marks every row on screen that plays what's playing now (main thread).
fn mark_rows() {
    NOW_KEY.with(|k| {
        let now = k.borrow();
        MARKABLE.with(|m| {
            for Markable { row, item, .. } in m.borrow().iter() {
                // SAFETY: a setter on our own row, on the main thread.
                unsafe { row.setPlaying(super::is_playing(item, &now)) };
            }
        });
    });
}

fn playing_changed(app: &AppHandle<Wry>, s: Brief) {
    let key = NowKey {
        context: s.queue.context.and_then(|c| Some((c.kind, c.id?))),
        album_id: s.track.as_ref().map(|t| t.album_id.clone()).filter(|a| !a.is_empty()),
        track_id: s.track.as_ref().map(|t| t.id.clone()),
    };
    let key_context = key.context.clone();
    let _ = app.run_on_main_thread(move || {
        let changed = NOW_KEY.with(|k| {
            let mut k = k.borrow_mut();
            let changed = *k != key;
            *k = key;
            changed
        });
        if changed {
            mark_rows();
        }
    });
    if s.status == PlayerStatus::Playing {
        super::siri_tell::playing(app, key_context.as_ref(), s.shuffle);
    }
    let playing = s.track.as_ref().map(|t| Playing {
        track_id: t.id.clone(),
        title: t.title.clone(),
        artist_id: t.artist_id.clone(),
        artist: t.artist_title.clone(),
    });
    let track = s.track.map(|t| t.id);
    let new_track = {
        let mut shown = SHOWN.lock();
        let cur = shown.get_or_insert_with(Shown::default);
        let new_track = cur.track != track;
        if !new_track && cur.shuffle == s.shuffle && cur.repeat == s.repeat {
            return;
        }
        cur.shuffle = s.shuffle;
        cur.repeat = s.repeat;
        if new_track {
            cur.track = track.clone();
            cur.liked = false;
        }
        new_track
    };
    let _ = app.run_on_main_thread(show_buttons);
    if new_track {
        *PLAYING.lock() = playing;
        // The Radio tab's first stations, and what Home says you played.
        refresh_soon(app);
        refresh_like(app, track);
    }
}

/// Looks up whether `track` is liked and shows it on the heart.
fn refresh_like(app: &AppHandle<Wry>, track: Option<String>) {
    let Some(track) = track else { return };
    let Some(likes) = app.try_state::<Likes>().map(|l| l.inner().clone()) else { return };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let liked = likes.is_liked(&track).await.unwrap_or(false);
        if let Some(s) = SHOWN.lock().as_mut().filter(|s| s.track.as_deref() == Some(track.as_str())) {
            s.liked = liked;
        }
        let _ = app.run_on_main_thread(show_buttons);
    });
}

/// Whether the library can be shown: signed in, and the server in reach.
pub(super) fn reach(app: &AppHandle<Wry>) -> Reach {
    let Some(plex) = app.try_state::<PlexState>() else { return Reach::Online };
    let others = app
        .try_state::<Backends>()
        .is_some_and(|b| b.records().servers.iter().any(|r| r.kind != BackendKind::Plex));
    super::reach(&plex.health(), plex.saved_sign_in(), others)
}

/// Signed out of Plex, whatever other servers are set up.
pub(super) fn signed_out(app: &AppHandle<Wry>) -> bool {
    app.try_state::<PlexState>().is_some_and(|plex| super::reach(&plex.health(), plex.saved_sign_in(), false) == Reach::SignedOut)
}

fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

/// What the tabs show, read off the main thread.
#[derive(Clone, PartialEq)]
struct TabData {
    reach: Reach,
    /// The app isn't set up yet: every tab says "Loading".
    loading: bool,
    home: Vec<CarSection>,
    library: Vec<CarItem>,
    downloaded: Vec<CarItem>,
    radio: Vec<CarItem>,
}

fn read_tabs(app: Option<&AppHandle<Wry>>, room: usize) -> TabData {
    let Some(app) = app else {
        return TabData {
            reach: Reach::Online,
            loading: true,
            home: Vec::new(),
            library: Vec::new(),
            downloaded: Vec::new(),
            radio: Vec::new(),
        };
    };
    let db = app.state::<DbHandle>();
    let read = |name: &str, f: &dyn Fn(&rusqlite::Connection) -> crate::error::AppResult<Vec<CarItem>>| {
        db.read(|c| f(c)).unwrap_or_else(|e| {
            tracing::warn!("CarPlay {name} not read: {e}");
            Vec::new()
        })
    };
    let reach = reach(app);
    let sections = || {
        db.read(|c| super::home_sections(c, room)).unwrap_or_else(|e| {
            tracing::warn!("CarPlay home not read: {e}");
            Vec::new()
        })
    };
    let message = |tab| {
        vec![CarSection {
            header: None,
            rows: super::tab_rows(tab, reach, Vec::new).into_iter().map(CarRow::Item).collect(),
        }]
    };
    // The picks stay for the drive; made again when the signal comes or goes.
    let radio = |kept: Option<&Kept>| {
        let playing = PLAYING.lock().clone();
        read("radio", &|c| {
            let mut picks = PICKS.lock();
            if picks.as_ref().is_none_or(|(p, offline)| p.is_empty() || *offline != kept.is_some()) {
                *picks = Some((RadioPicks::draw(c, kept)?, kept.is_some()));
            }
            let p = picks.as_ref().map(|(p, _)| p.clone()).unwrap_or_default();
            super::radio(c, playing.as_ref(), &p)
        })
    };
    // Out of reach, the lists keep what plays from the phone (and, with the
    // setting off, say what needs a connection).
    if reach == Reach::Unreachable {
        let kept = db.read(Kept::read).unwrap_or_default();
        let only = offline_only(app);
        let home = super::offline_sections(sections(), &kept, only);
        return TabData {
            reach,
            loading: false,
            home: if home.is_empty() { message(Tab::Home) } else { home },
            library: super::offline_tab(super::library(can_search()), &kept, only),
            downloaded: read("downloads", &|c| super::downloaded(c, room)),
            radio: super::offline_tab(radio(Some(&kept)), &kept, only),
        };
    }
    // Home keeps its sections and its row of covers; a message (signed
    // out) is a single plain section.
    let home = match reach {
        Reach::Online => sections(),
        _ => message(Tab::Home),
    };
    TabData {
        reach,
        loading: false,
        home,
        library: super::tab_rows(Tab::Library, reach, || super::library(can_search())),
        downloaded: super::tab_rows(Tab::Downloaded, reach, || read("downloads", &|c| super::downloaded(c, room))),
        radio: super::tab_rows(Tab::Radio, reach, || radio(None)),
    }
}

/// "Show downloads only when offline" (blocking: off the main thread only).
fn offline_only(app: &AppHandle<Wry>) -> bool {
    let Some(s) = app.try_state::<SettingsState>() else { return true };
    tauri::async_runtime::block_on(s.get()).map(|s| s.carplay_offline_downloads).unwrap_or(true)
}

/// Plays on where you left off as the car connects, if the setting says
/// so ([`super::on_connect`] decides), once per connection. Main thread;
/// the player is asked off it.
fn resume_on_connect() {
    let Some(app) = APP.get().cloned() else { return };
    if RESUMED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let since_disconnect_s = LAST_LEFT
        .lock()
        .map(|(mono, wall)| super::since_left(mono.elapsed().as_secs(), wall.elapsed().ok().map(|d| d.as_secs())));
    tauri::async_runtime::spawn(async move {
        // How things stand when the player is asked, not when the car came.
        let reach = reach(&app);
        let Some(settings) = app.try_state::<SettingsState>() else { return };
        let resume_on = settings.get().await.map(|s| s.carplay_resume).unwrap_or(true);
        let player = app.state::<PlayerHandle>().inner().clone();
        let Ok(state) = player.state().await else { return };
        let track = match state.track {
            Some(t) => {
                let id = t.id.clone();
                let kept = app
                    .state::<DbHandle>()
                    .read_async(move |c| Ok(crate::downloads::store::file(c, &id)?.is_some_and(|f| f.state == "done")))
                    .await
                    .unwrap_or(false);
                Some((t.id, kept))
            }
            None => None,
        };
        let c = Connect { resume_on, reach, status: state.status, track, since_disconnect_s };
        if super::on_connect(&c) == OnConnect::Resume {
            tracing::info!("CarPlay: playing on where it left off");
            if let Err(e) = player.resume().await {
                tracing::warn!("CarPlay resume failed: {e}");
            }
        }
    });
}

/// Each tabs rebuild asked for; an older read that lands after a newer one
/// is dropped.
static TABS_ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Reads the tabs off the main thread, then builds and shows them there,
/// so a slow read never holds up the car's screen.
fn show_tabs() {
    use std::sync::atomic::Ordering;
    if CAR.with(|c| c.borrow().is_none()) {
        return;
    }
    let asked = TABS_ASKED.fetch_add(1, Ordering::SeqCst) + 1;
    let room = MainThreadMarker::new().map_or(super::LIST_SHORT, room);
    let Some(app) = APP.get().cloned() else {
        build_tabs(read_tabs(None, room), ExplicitRows::default(), asked);
        return;
    };
    tauri::async_runtime::spawn_blocking(move || {
        let data = read_tabs(Some(&app), room);
        let marks = tab_marks(&app, &data);
        let _ = app.run_on_main_thread(move || build_tabs(data, marks, asked));
    });
}

/// The explicit marks for every tab's rows (blocking: off the main thread).
fn tab_marks(app: &AppHandle<Wry>, data: &TabData) -> ExplicitRows {
    let db = app.state::<DbHandle>();
    db.read(|c| {
        let mut m = super::explicit_sections(c, &data.home)?;
        m.extend(super::explicit_rows(c, data.library.iter().chain(&data.downloaded).chain(&data.radio))?);
        Ok(m)
    })
    .unwrap_or_else(|e| {
        tracing::debug!("CarPlay explicit marks not read: {e}");
        ExplicitRows::default()
    })
}

/// Rows the car shows now; some cut lists short while driving.
fn room(mtm: MainThreadMarker) -> usize {
    // SAFETY: a class property, read on the main thread.
    unsafe { CPListTemplate::maximumItemCount(mtm) }
}

fn plain_section(items: &[CarItem]) -> Vec<CarSection> {
    vec![CarSection { header: None, rows: items.iter().cloned().map(CarRow::Item).collect() }]
}

/// Shows the tabs (main thread), unless a newer read was asked for
/// meanwhile. The first time for a car they're built; after that, only the
/// tabs that changed get their new rows, in place.
fn build_tabs(data: TabData, marks: ExplicitRows, asked: u64) {
    if TABS_ASKED.load(std::sync::atomic::Ordering::SeqCst) != asked {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else { return };
    let Some(controller) = CAR.with(|c| c.borrow().clone()) else { return };
    REACH.with(|r| r.set((!data.loading).then_some(data.reach)));
    EXPLICIT.with(|e| *e.borrow_mut() = marks.clone());
    let shown = TABS.with(|t| {
        let mut t = t.borrow_mut();
        let Some(tabs) = t.as_mut() else { return false };
        update_tabs(mtm, tabs, data.clone(), marks.clone());
        true
    });
    if shown {
        return;
    }
    let make = |tab: Tab, title: &str, symbol: &str, sections: &[CarSection]| {
        let t = on_tab(tab, || sections_template(mtm, title, sections, data.loading));
        // SAFETY: plain setters on a template we own.
        unsafe {
            t.setTabTitle(Some(&ns(title)));
            t.setTabImage(symbol_image(symbol).as_deref());
        }
        t
    };
    let tabs = Tabs {
        home: make(Tab::Home, "Home", "house", &data.home),
        library: make(Tab::Library, "Library", "books.vertical", &plain_section(&data.library)),
        downloaded: make(Tab::Downloaded, "Downloaded", "arrow.down.circle", &plain_section(&data.downloaded)),
        radio: make(Tab::Radio, "Radio", "dot.radiowaves.left.and.right", &plain_section(&data.radio)),
        data,
        marks,
    };
    let bar: Vec<Retained<CPTemplate>> =
        [&tabs.home, &tabs.library, &tabs.downloaded, &tabs.radio].into_iter().map(|t| Retained::into_super(t.clone())).collect();
    // SAFETY: CarPlay calls on the main thread with templates we built.
    unsafe {
        let bar = CPTabBarTemplate::initWithTemplates(CPTabBarTemplate::alloc(mtm), &NSArray::from_retained_slice(&bar));
        controller.setRootTemplate_animated_completion(&bar, false, Some(&logged("showing the tabs")));
    }
    TABS.with(|t| *t.borrow_mut() = Some(tabs));
    set_up_now_playing(mtm);
}

/// Builds a tab's rows, so they're known as that tab's.
fn on_tab<T>(tab: Tab, build: impl FnOnce() -> T) -> T {
    BUILDING.with(|b| b.set(Some(tab)));
    let out = build();
    BUILDING.with(|b| b.set(None));
    out
}

/// Gives the tabs that changed their new rows (main thread).
fn update_tabs(mtm: MainThreadMarker, tabs: &mut Tabs, data: TabData, marks: ExplicitRows) {
    let all = tabs.marks != marks || tabs.data.loading != data.loading;
    let was = &tabs.data;
    let changed = [
        (Tab::Home, &tabs.home, all || was.home != data.home),
        (Tab::Library, &tabs.library, all || was.library != data.library),
        (Tab::Downloaded, &tabs.downloaded, all || was.downloaded != data.downloaded),
        (Tab::Radio, &tabs.radio, all || was.radio != data.radio),
    ];
    for (tab, template, changed) in changed {
        if !changed {
            continue;
        }
        // The old rows go.
        MARKABLE.with(|m| m.borrow_mut().retain(|r| r.tab != Some(tab)));
        let plain;
        let sections = match tab {
            Tab::Home => {
                // Only Home has rows of covers.
                COVER_ROWS.with(|m| m.borrow_mut().clear());
                &data.home
            }
            Tab::Library => {
                plain = plain_section(&data.library);
                &plain
            }
            Tab::Downloaded => {
                plain = plain_section(&data.downloaded);
                &plain
            }
            Tab::Radio => {
                plain = plain_section(&data.radio);
                &plain
            }
        };
        let built = on_tab(tab, || list_sections(mtm, sections, data.loading));
        // SAFETY: main thread, sections we own.
        unsafe { template.updateSections(&NSArray::from_retained_slice(&built)) };
        say_empty(template, built.is_empty());
    }
    tabs.data = data;
    tabs.marks = marks;
}

/// Gives the shared Now Playing its buttons (shuffle, repeat, a heart) and
/// the Up next button, once.
fn set_up_now_playing(mtm: MainThreadMarker) {
    if NOW.with(|n| n.borrow().is_some()) {
        return;
    }
    let shuffle_tapped = RcBlock::new(|_b: NonNull<CPNowPlayingButton>| {
        let on = !SHOWN.lock().as_ref().is_some_and(|s| s.shuffle);
        with_player(move |p| async move { p.set_shuffle(on).await });
    });
    let repeat_tapped = RcBlock::new(|_b: NonNull<CPNowPlayingButton>| {
        let r = super::next_repeat(SHOWN.lock().as_ref().map(|s| s.repeat).unwrap_or_default());
        with_player(move |p| async move { p.set_repeat(r).await });
    });
    let like_tapped = RcBlock::new(|_b: NonNull<CPNowPlayingButton>| toggle_like());
    let Some(heart) = symbol_image("heart.fill") else { return };
    let observer: Retained<UpNextObserver> = {
        let this = UpNextObserver::alloc(mtm).set_ivars(());
        // SAFETY: NSObject's init on our own subclass.
        unsafe { msg_send![super(this), init] }
    };
    // SAFETY: the system buttons and the shared template, set up on the main
    // thread; CarPlay copies the handlers.
    unsafe {
        let shuffle = CPNowPlayingShuffleButton::initWithHandler(CPNowPlayingShuffleButton::alloc(mtm), Some(&shuffle_tapped));
        let repeat = CPNowPlayingRepeatButton::initWithHandler(CPNowPlayingRepeatButton::alloc(mtm), Some(&repeat_tapped));
        let like = CPNowPlayingImageButton::initWithImage_handler(CPNowPlayingImageButton::alloc(mtm), &heart, Some(&like_tapped));
        let np = CPNowPlayingTemplate::sharedTemplate(mtm);
        let buttons: [Retained<CPNowPlayingButton>; 3] = [
            Retained::into_super(shuffle.clone()),
            Retained::into_super(repeat.clone()),
            Retained::into_super(like.clone()),
        ];
        np.updateNowPlayingButtons(&NSArray::from_retained_slice(&buttons));
        np.setUpNextButtonEnabled(true);
        np.setAlbumArtistButtonEnabled(true);
        np.addObserver(ProtocolObject::from_ref(&*observer));
        NOW.with(|n| *n.borrow_mut() = Some(NowButtons { shuffle, repeat, like, _observer: observer }));
    }
    show_buttons();
}

/// Shows shuffle, repeat and the heart as they stand (main thread).
fn show_buttons() {
    let shown = SHOWN.lock().clone().unwrap_or_default();
    NOW.with(|n| {
        let Some(b) = &*n.borrow() else { return };
        // SAFETY: setters on our own buttons, on the main thread.
        unsafe {
            b.shuffle.setSelected(shown.shuffle);
            b.repeat.setSelected(shown.repeat != Repeat::Off);
            b.like.setEnabled(shown.track.is_some());
            b.like.setSelected(shown.liked);
        }
    });
}

/// Runs a player call in the background, logging a failure.
fn with_player<F, Fut>(f: F)
where
    F: FnOnce(PlayerHandle) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = crate::error::AppResult<()>> + Send + 'static,
{
    let Some(app) = APP.get() else { return };
    let player = app.state::<PlayerHandle>().inner().clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = f(player).await {
            tracing::warn!("CarPlay button failed: {e}");
        }
    });
}

/// The heart: likes the playing song, or takes the like back.
fn toggle_like() {
    let Some(app) = APP.get() else { return };
    let Some(likes) = app.try_state::<Likes>().map(|l| l.inner().clone()) else { return };
    let Some((track, liked)) = SHOWN.lock().as_ref().and_then(|s| Some((s.track.clone()?, s.liked))) else { return };
    // Shown at once; `likes://changed` confirms it.
    if let Some(s) = SHOWN.lock().as_mut() {
        s.liked = !liked;
    }
    show_buttons();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = likes.set(vec![track.clone()], !liked).await {
            tracing::warn!("CarPlay like failed: {e}");
            // It didn't go through: the heart goes back.
            let _ = app.run_on_main_thread(move || {
                if let Some(s) = SHOWN.lock().as_mut()
                    && super::like_goes_back(s.track.as_deref(), s.liked, &track, !liked)
                {
                    s.liked = liked;
                }
                show_buttons();
            });
        }
    });
}

/// Screens CarPlay lets an audio app stack, the tab bar included.
const DEPTH_MAX: usize = 5;

/// A completion block for a push or pop: CarPlay reports a failure to it
/// instead of throwing (which would end the app).
fn logged(what: &'static str) -> RcBlock<dyn Fn(Bool, *mut NSError)> {
    RcBlock::new(move |ok: Bool, _error: *mut NSError| {
        if !ok.as_bool() {
            tracing::warn!("CarPlay {what} refused");
        }
    })
}

/// Shows a template. One already in the stack (Now Playing, when a song is
/// picked in a list opened from it) is gone back to, as CarPlay won't stack
/// a template twice. When the screens are as deep as CarPlay allows, back to
/// the tabs first, then the push.
///
/// # Safety
/// Main thread.
unsafe fn push(controller: &Retained<CPInterfaceController>, t: &CPTemplate) {
    // SAFETY: the caller is on the main thread.
    let stack = unsafe { controller.templates() };
    if stack.to_vec().iter().any(|s| std::ptr::eq(&**s, t)) {
        // SAFETY: main thread; `t` is in the stack.
        unsafe { controller.popToTemplate_animated_completion(t, true, Some(&logged("pop to a screen"))) };
        return;
    }
    if stack.count() < DEPTH_MAX {
        // SAFETY: main thread.
        unsafe { controller.pushTemplate_animated_completion(t, true, Some(&logged("push"))) };
        return;
    }
    let (c, t) = (controller.clone(), t.retain());
    // Push once the pop is done, so the two don't cross.
    let then = RcBlock::new(move |_popped: Bool, _error: *mut NSError| {
        // SAFETY: CarPlay calls completions on the main thread.
        unsafe { c.pushTemplate_animated_completion(&t, true, Some(&logged("push"))) };
    });
    // SAFETY: main thread.
    unsafe { controller.popToRootTemplateAnimated_completion(false, Some(&then)) };
}

/// Now Playing's album button: the playing song's album, opened to its
/// songs to play from.
fn show_now_album() {
    let Some(app) = APP.get() else { return };
    let now = NOW_KEY.with(|k| k.borrow().clone());
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let db = app.state::<DbHandle>();
        match db.read(|c| super::now_album(c, &now)) {
            Ok(Some(list)) => {
                let _ = app.run_on_main_thread(move || {
                    if let Some(app) = APP.get() {
                        open_list(app, &list, 0, None);
                    }
                });
            }
            Ok(None) => {}
            Err(e) => tracing::warn!("CarPlay album not read: {e}"),
        }
    });
}

/// Up next: the queue as a list; picking a song plays it.
fn show_up_next() {
    let Some(app) = APP.get() else { return };
    let player = app.state::<PlayerHandle>().inner().clone();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let (items, marks) = match player.state().await {
            Ok(s) => {
                let items = super::up_next(&s.queue);
                let db = app.state::<DbHandle>().inner().clone();
                let marks = db.read_async(move |c| super::explicit_queue(c, &s.queue)).await.unwrap_or_default();
                (items, marks)
            }
            Err(e) => {
                tracing::warn!("CarPlay queue not read: {e}");
                (Vec::new(), ExplicitRows::default())
            }
        };
        let _ = app.run_on_main_thread(move || {
            EXPLICIT.with(|e| *e.borrow_mut() = marks);
            let Some(controller) = CAR.with(|c| c.borrow().clone()) else { return };
            let Some(mtm) = MainThreadMarker::new() else { return };
            let t = list_template(mtm, "Up next", &items, false);
            // SAFETY: main thread, our template.
            unsafe { push(&controller, &t) };
        });
    });
}

/// An SF Symbol, for tab icons.
fn symbol_image(name: &str) -> Option<Retained<objc2_ui_kit::UIImage>> {
    // A class method that returns nil for an unknown name.
    objc2_ui_kit::UIImage::systemImageNamed(&ns(name))
}

fn list_template(mtm: MainThreadMarker, title: &str, items: &[CarItem], loading: bool) -> Retained<CPListTemplate> {
    sections_template(mtm, title, &plain_section(items), loading)
}

fn sections_template(mtm: MainThreadMarker, title: &str, sections: &[CarSection], loading: bool) -> Retained<CPListTemplate> {
    let built = list_sections(mtm, sections, loading);
    // SAFETY: a template made from sections we own.
    let t = unsafe {
        CPListTemplate::initWithTitle_sections(CPListTemplate::alloc(mtm), Some(&ns(title)), &NSArray::from_retained_slice(&built))
    };
    say_empty(&t, built.is_empty());
    t
}

/// What a list with no rows says.
fn say_empty(t: &CPListTemplate, empty: bool) {
    let said: &[Retained<NSString>] = if empty { &[ns("Nothing here yet")] } else { &[] };
    // SAFETY: a setter on our own template, on the main thread.
    unsafe { t.setEmptyViewTitleVariants(&NSArray::from_retained_slice(said)) };
}

fn list_sections(mtm: MainThreadMarker, sections: &[CarSection], loading: bool) -> Vec<Retained<CPListSection>> {
    if loading {
        let rows: Vec<Retained<ProtocolObject<dyn CPListTemplateItem>>> =
            vec![ProtocolObject::from_retained(text_row(mtm, "Loading…", None))];
        // SAFETY: a section made from rows we own.
        vec![unsafe { CPListSection::initWithItems(CPListSection::alloc(), &NSArray::from_retained_slice(&rows)) }]
    } else {
        sections
            .iter()
            .filter(|s| !s.rows.is_empty())
            .map(|s| {
                let rows: Vec<Retained<ProtocolObject<dyn CPListTemplateItem>>> = s
                    .rows
                    .iter()
                    .map(|r| match r {
                        CarRow::Item(i) => ProtocolObject::from_retained(row(mtm, i)),
                        CarRow::Covers { title, items } => ProtocolObject::from_retained(covers_row(mtm, title, items)),
                    })
                    .collect();
                let rows = NSArray::from_retained_slice(&rows);
                // SAFETY: a section made from rows we own.
                unsafe {
                    match &s.header {
                        Some(h) => CPListSection::initWithItems_header_sectionIndexTitle(
                            CPListSection::alloc(),
                            &rows,
                            Some(&ns(h)),
                            None,
                        ),
                        None => CPListSection::initWithItems(CPListSection::alloc(), &rows),
                    }
                }
            })
            .collect()
    }
}

/// A row of covers under a title; tapping a cover plays it. Each cover
/// starts as a note and is swapped in as it loads. iOS 26 and later take
/// one element per cover (each updated on its own); older ones a list of
/// images, replaced whole.
fn covers_row(mtm: MainThreadMarker, title: &str, items: &[CarItem]) -> Retained<CPListImageRowItem> {
    let items: Vec<CarItem> = items.iter().take(super::COVERS_MAX).cloned().collect();
    let placeholder = symbol_image("music.note");
    let images: Vec<Retained<objc2_ui_kit::UIImage>> = items.iter().filter_map(|_| placeholder.clone()).collect();
    let titles: Vec<Retained<NSString>> = items.iter().map(|i| ns(&i.title)).collect();
    let elements_api = AnyClass::get(c"CPListImageRowItemRowElement").is_some() && images.len() == items.len();
    let (r, elements) = if elements_api {
        let elements: Vec<Retained<CPListImageRowItemRowElement>> = images
            .iter()
            .zip(&items)
            .map(|(img, i)| {
                // SAFETY: the element's initialiser with our image and strings.
                unsafe {
                    CPListImageRowItemRowElement::initWithImage_title_subtitle(
                        CPListImageRowItemRowElement::alloc(mtm),
                        img,
                        Some(&ns(&i.title)),
                        i.subtitle.as_deref().map(ns).as_deref(),
                    )
                }
            })
            .collect();
        // SAFETY: the row's initialiser with elements we own.
        let r = unsafe {
            CPListImageRowItem::initWithText_elements_allowsMultipleLines(
                CPListImageRowItem::alloc(mtm),
                Some(&ns(title)),
                &NSArray::from_slice(&elements.iter().map(|e| &**e).collect::<Vec<_>>()),
                false,
            )
        };
        (r, elements)
    } else {
        // SAFETY: the older initialiser, our images and titles, one each.
        #[allow(deprecated)]
        let r = unsafe {
            CPListImageRowItem::initWithText_images_imageTitles(
                CPListImageRowItem::alloc(mtm),
                &ns(title),
                &NSArray::from_retained_slice(&images),
                &NSArray::from_retained_slice(&titles),
            )
        };
        (r, Vec::new())
    };
    let actions: Vec<CarAction> = items.iter().map(|i| i.action.clone()).collect();
    let handler = RcBlock::new(
        move |_row: NonNull<CPListImageRowItem>, index: isize, done: *mut block2::DynBlock<dyn Fn()>| {
            if let Some(a) = usize::try_from(index).ok().and_then(|i| actions.get(i)) {
                picked(a);
            }
            if !done.is_null() {
                // SAFETY: CarPlay's completion block, called once.
                unsafe { (*done).call(()) };
            }
        },
    );
    // SAFETY: setter on our own row; CarPlay copies the handler.
    unsafe { r.setListImageRowHandler(Some(&handler)) };
    if let Some(app) = APP.get() {
        let id = COVER_IDS.with(|n| {
            let id = n.get() + 1;
            n.set(id);
            id
        });
        COVER_ROWS.with(|m| {
            m.borrow_mut().insert(id, CoverRow { row: r.clone(), images, elements });
        });
        for (i, item) in items.iter().enumerate() {
            if let Some(thumb) = &item.thumb {
                load_cover(app, thumb.clone(), id, i);
            }
        }
    }
    r
}

/// A row of covers being filled in (main thread only).
struct CoverRow {
    row: Retained<CPListImageRowItem>,
    /// The older API: every image, replaced whole.
    images: Vec<Retained<objc2_ui_kit::UIImage>>,
    /// iOS 26 and later: one element per cover.
    elements: Vec<Retained<CPListImageRowItemRowElement>>,
}

thread_local! {
    static COVER_ROWS: RefCell<std::collections::HashMap<u64, CoverRow>> = RefCell::new(std::collections::HashMap::new());
    static COVER_IDS: Cell<u64> = const { Cell::new(0) };
}

/// Fetches cover `i` of row `id` and shows it; only the numbers cross
/// threads, the row stays on the main thread.
fn load_cover(app: &AppHandle<Wry>, thumb: String, id: u64, i: usize) {
    let art = app.state::<ArtCache>().inner().clone();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let Ok(img) = art.get_or_fetch(&thumb, COVER_PX, COVER_PX).await else { return };
        let _ = app.run_on_main_thread(move || {
            // SAFETY: setting an image on our own row on the main thread.
            unsafe {
                let Some(image) = cover_image(&img.bytes) else { return };
                COVER_ROWS.with(|m| {
                    let mut m = m.borrow_mut();
                    let Some(c) = m.get_mut(&id) else { return };
                    if let Some(e) = c.elements.get(i) {
                        e.setImage(&image);
                    } else if let Some(slot) = c.images.get_mut(i) {
                        *slot = image;
                        #[allow(deprecated)]
                        c.row.updateImages(&NSArray::from_retained_slice(&c.images));
                    }
                });
            }
        });
    });
}

fn text_row(mtm: MainThreadMarker, text: &str, detail: Option<&str>) -> Retained<CPListItem> {
    // SAFETY: the designated initialiser with our strings.
    unsafe {
        CPListItem::initWithText_detailText_image(
            CPListItem::alloc(mtm),
            Some(&ns(text)),
            detail.map(ns).as_deref(),
            None,
        )
    }
}

/// A row's text, cover and explicit mark, with nothing to pick yet.
fn plain_row(mtm: MainThreadMarker, item: &CarItem) -> Retained<CPListItem> {
    let r = text_row(mtm, &item.title, item.subtitle.as_deref());
    if EXPLICIT.with(|e| e.borrow().marks(item)) {
        // SAFETY: CPListItem's explicitContent setter (iOS 14), on our own
        // row on the main thread.
        let _: () = unsafe { msg_send![&*r, setExplicitContent: true] };
    }
    if let (Some(thumb), Some(app)) = (&item.thumb, APP.get()) {
        load_art(app, thumb.clone(), OnMain(r.clone()));
    }
    if matches!(item.action, CarAction::Open(_)) {
        // SAFETY: a setter on our own row, on the main thread.
        unsafe { r.setAccessoryType(CPListItemAccessoryType::DisclosureIndicator) };
    }
    r
}

fn row(mtm: MainThreadMarker, item: &CarItem) -> Retained<CPListItem> {
    let r = plain_row(mtm, item);
    let action = item.action.clone();
    if matches!(
        action,
        CarAction::Play(_) | CarAction::Shuffle(_) | CarAction::Open(CarList::Songs { .. }) | CarAction::PlayFrom { .. }
    ) {
        // SAFETY: a setter on our own row, on the main thread.
        unsafe { r.setPlaying(NOW_KEY.with(|k| super::is_playing(item, &k.borrow()))) };
        MARKABLE.with(|m| {
            let mut m = m.borrow_mut();
            if m.len() >= MARKED_MAX {
                m.pop_front();
            }
            m.push_back(Markable { tab: BUILDING.with(Cell::get), row: r.clone(), item: item.clone() });
        });
    }
    if action == CarAction::Info {
        return r;
    }
    let handler = RcBlock::new(
        move |_item: NonNull<ProtocolObject<dyn CPSelectableListItem>>, done: *mut block2::DynBlock<dyn Fn()>| {
            picked(&action);
            if !done.is_null() {
                // SAFETY: CarPlay's completion block, called once.
                unsafe { (*done).call(()) };
            }
        },
    );
    // SAFETY: a setter on our own row; the handler is copied by CarPlay.
    unsafe { r.setHandler(Some(&handler)) };
    r
}

/// Fetches a row's cover through the art cache and sets it when it comes.
/// A row handed to a background task and back; it is only touched again on
/// the main thread.
struct OnMain(Retained<CPListItem>);
// SAFETY: the row is created on the main thread and only used there again
// (inside `run_on_main_thread`); the task in between just carries it.
unsafe impl Send for OnMain {}

impl OnMain {
    fn into_row(self) -> Retained<CPListItem> {
        self.0
    }
}

fn load_art(app: &AppHandle<Wry>, thumb: String, row: OnMain) {
    let art = app.state::<ArtCache>().inner().clone();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let Ok(img) = art.get_or_fetch(&thumb, ART_PX, ART_PX).await else { return };
        let _ = app.run_on_main_thread(move || {
            let row = row.into_row();
            // SAFETY: setting an image on our own row on the main thread.
            unsafe {
                if let Some(image) = cover_image(&img.bytes) {
                    row.setImage(Some(&image));
                }
            }
        });
    });
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

unsafe extern "C" {
    fn CGImageGetWidth(image: *mut std::ffi::c_void) -> usize;
    fn CGImageGetHeight(image: *mut std::ffi::c_void) -> usize;
    fn CGImageCreateWithImageInRect(image: *mut std::ffi::c_void, rect: Rect) -> *mut std::ffi::c_void;
    fn CGImageRelease(image: *mut std::ffi::c_void);
}

/// A cover from bytes, cropped to a square around its middle: CarPlay
/// draws a wide or tall picture narrower, which shifts the row's text.
fn cover_image(bytes: &[u8]) -> Option<Retained<objc2_ui_kit::UIImage>> {
    // SAFETY: UIImage from bytes; CoreGraphics' own create/release pair on
    // the image's CGImage; the cropped image is wrapped before release.
    unsafe {
        let image = objc2_ui_kit::UIImage::imageWithData(&NSData::with_bytes(bytes))?;
        let cg: *mut std::ffi::c_void = msg_send![&*image, CGImage];
        if cg.is_null() {
            return Some(image);
        }
        let Some((x, y, side)) = super::square_crop(CGImageGetWidth(cg), CGImageGetHeight(cg)) else {
            return Some(image);
        };
        let rect = Rect { x: x as f64, y: y as f64, w: side as f64, h: side as f64 };
        let cropped = CGImageCreateWithImageInRect(cg, rect);
        if cropped.is_null() {
            return Some(image);
        }
        // Keep the picture's own scale and orientation.
        let scale: f64 = msg_send![&*image, scale];
        let orientation: isize = msg_send![&*image, imageOrientation];
        let ui_class = objc2_ui_kit::UIImage::class();
        let square: Option<Retained<objc2_ui_kit::UIImage>> =
            msg_send![ui_class, imageWithCGImage: cropped, scale: scale, orientation: orientation];
        CGImageRelease(cropped);
        square.or(Some(image))
    }
}

/// Row covers: CarPlay draws them small.
const ART_PX: u32 = 120;
/// Covers in a row of covers are bigger.
const COVER_PX: u32 = 240;

fn picked(action: &CarAction) {
    let Some(app) = APP.get() else { return };
    match action {
        CarAction::Open(list) => open_list(app, list, 0, None),
        CarAction::Turn { list, page, room } => open_list(app, list, *page, Some(*room)),
        CarAction::Jump(item_id) => {
            let item_id = item_id.clone();
            with_player(move |p| async move { p.queue_jump(item_id).await });
            // Back to Now Playing, which Up next was opened from.
            if let Some(controller) = CAR.with(|c| c.borrow().clone()) {
                // SAFETY: main thread (list handlers run there).
                unsafe { controller.popTemplateAnimated_completion(true, None) };
            }
        }
        CarAction::Info => {}
        CarAction::Search => open_search(),
        CarAction::ShuffleLibrary => {
            let offline = REACH.with(Cell::get) == Some(Reach::Unreachable);
            let player = app.state::<PlayerHandle>().inner().clone();
            let db = app.state::<DbHandle>().inner().clone();
            tauri::async_runtime::spawn(async move {
                let read = if offline { super::shuffle_downloads_context } else { super::shuffle_library_context };
                let played = match db.read_async(read).await {
                    Ok(ctx) => player.play_context_from(ctx, None, None, Some(true)).await,
                    Err(e) => Err(e),
                };
                if let Err(e) = played {
                    wouldnt_play(&e);
                }
            });
            show_now_playing();
        }
        CarAction::Play(ctx)
        | CarAction::Shuffle(ctx)
        | CarAction::PlayFrom { context: ctx, .. }
        | CarAction::Start { context: ctx, .. } => {
            let player = app.state::<PlayerHandle>().inner().clone();
            let ctx = ctx.clone();
            let shuffle = matches!(action, CarAction::Shuffle(_) | CarAction::Start { shuffle: true, .. }).then_some(true);
            let (start, index) = match action {
                CarAction::PlayFrom { track_id, index, .. } => (Some(track_id.clone()), Some(*index)),
                _ => (None, None),
            };
            tauri::async_runtime::spawn(async move {
                if let Err(e) = player.play_context_from(ctx, start, index, shuffle).await {
                    wouldnt_play(&e);
                }
            });
            show_now_playing();
        }
        CarAction::PlaySong { album_id, track_id } => {
            let player = app.state::<PlayerHandle>().inner().clone();
            let ctx = PlayContext { kind: ContextKind::Album, id: Some(album_id.clone()), track_ids: None };
            let start = Some(track_id.clone());
            tauri::async_runtime::spawn(async move {
                if let Err(e) = player.play_context_from(ctx, start, None, Some(false)).await {
                    wouldnt_play(&e);
                }
            });
            show_now_playing();
        }
    }
}

/// A picked row didn't play: says so on the car's screen, where otherwise
/// nothing would happen.
fn wouldnt_play(e: &crate::error::AppError) {
    tracing::warn!("CarPlay play failed: {e}");
    let Some(app) = APP.get() else { return };
    let _ = app.run_on_main_thread(|| {
        let offline = REACH.with(Cell::get) == Some(Reach::Unreachable);
        say(super::wont_play(offline));
    });
}

/// A message over what's showing, with an OK (main thread). The car picks
/// the longest of the two that fits.
fn say(said: [&str; 2]) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let Some(controller) = CAR.with(|c| c.borrow().clone()) else { return };
    let c = controller.clone();
    let ok = RcBlock::new(move |_: NonNull<CPAlertAction>| {
        // SAFETY: CarPlay calls the handler on the main thread.
        unsafe { c.dismissTemplateAnimated_completion(true, Some(&logged("closing a message"))) };
    });
    // SAFETY: an alert made on the main thread from strings and an action we
    // own; a refusal (another message is up) comes to the completion.
    unsafe {
        let action = CPAlertAction::initWithTitle_style_handler(CPAlertAction::alloc(), &ns("OK"), CPAlertActionStyle::Default, RcBlock::as_ptr(&ok));
        let alert = CPAlertTemplate::initWithTitleVariants_actions(
            CPAlertTemplate::alloc(mtm),
            &NSArray::from_retained_slice(&said.map(ns)),
            &NSArray::from_retained_slice(&[action]),
        );
        controller.presentTemplate_animated_completion(&alert, true, Some(&logged("showing a message")));
    }
}

/// Whether this iPhone lets a music app search in the car: from iOS 27.
/// Showing a search before that ends the app.
fn can_search() -> bool {
    objc2::available!(ios = 27.0)
}

/// Opens the search, or says to ask Siri while the car hides the keyboard
/// (main thread).
fn open_search() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let Some(controller) = CAR.with(|c| c.borrow().clone()) else { return };
    if !can_search() {
        return;
    }
    let no_keyboard = LIMITS.with(|l| {
        // SAFETY: a property of the session, on the main thread.
        l.borrow().as_ref().is_some_and(|l| unsafe { l.session.limitedUserInterfaces() }.contains(CPLimitableUserInterface::Keyboard))
    });
    if no_keyboard {
        say(super::NO_KEYBOARD);
        return;
    }
    let delegate: Retained<SearchDelegate> = {
        let this = SearchDelegate::alloc(mtm).set_ivars(());
        // SAFETY: NSObject's init on our own subclass.
        unsafe { msg_send![super(this), init] }
    };
    // SAFETY: a template made on the main thread; its delegate is kept with
    // it in SEARCH.
    let template = unsafe {
        let t = CPSearchTemplate::new(mtm);
        t.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        t
    };
    SEARCH.with(|s| {
        *s.borrow_mut() = Some(Search { _delegate: delegate, query: String::new(), rows: Vec::new() });
    });
    // CarPlay throws at a screen it doesn't allow an app; the car stays as
    // it is then.
    let shown = objc2::exception::catch(std::panic::AssertUnwindSafe(|| {
        // SAFETY: main thread, our template.
        unsafe { push(&controller, &template) }
    }));
    if let Err(e) = shown {
        tracing::warn!("CarPlay search refused: {e:?}");
        say(super::NO_KEYBOARD);
    }
}

/// CarPlay's block for a search's results, handed to a background task and
/// back.
struct Results(RcBlock<dyn Fn(NonNull<NSArray<CPListItem>>)>);
// SAFETY: taken on the main thread and only called there again (inside
// `run_on_main_thread`); the task in between just carries it.
unsafe impl Send for Results {}

impl Results {
    fn give(self, rows: &[Retained<CPListItem>]) {
        self.0.call((NonNull::from(&*NSArray::from_retained_slice(rows)),));
    }
}

/// Looks up what's typed off the main thread and gives CarPlay the rows.
/// Every search asked for is answered; one typed past already with the rows
/// showing.
fn search_for(query: String, done: &block2::DynBlock<dyn Fn(NonNull<NSArray<CPListItem>>)>) {
    let done = Results(done.copy());
    let Some(app) = APP.get().cloned() else { return done.give(&[]) };
    SEARCH.with(|s| {
        if let Some(s) = s.borrow_mut().as_mut() {
            s.query = query.clone();
        }
    });
    let offline = REACH.with(Cell::get) == Some(Reach::Unreachable);
    tauri::async_runtime::spawn_blocking(move || {
        let db = app.state::<DbHandle>().inner().clone();
        let offline = offline.then(|| offline_view(&app, &db));
        let items = super::search_rows(&db, &query, offline.as_ref()).unwrap_or_else(|e| {
            tracing::warn!("CarPlay search failed: {e}");
            Vec::new()
        });
        let marks = db.read(|c| super::explicit_rows(c, &items)).unwrap_or_default();
        let _ = app.run_on_main_thread(move || {
            let Some(mtm) = MainThreadMarker::new() else { return };
            let rows = SEARCH.with(|s| {
                let mut s = s.borrow_mut();
                let s = s.as_mut()?;
                if s.query == query {
                    EXPLICIT.with(|e| *e.borrow_mut() = marks);
                    s.rows = items.into_iter().map(|i| (plain_row(mtm, &i), i)).collect();
                }
                Some(s.rows.iter().map(|(r, _)| r.clone()).collect::<Vec<_>>())
            });
            done.give(&rows.unwrap_or_default());
        });
    });
}

/// The search's results as a list (main thread).
fn show_found() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let Some(controller) = CAR.with(|c| c.borrow().clone()) else { return };
    let found = SEARCH.with(|s| s.borrow().as_ref().map(|s| (s.query.clone(), s.rows.iter().map(|(_, i)| i.clone()).collect::<Vec<_>>())));
    let Some((query, items)) = found.filter(|(_, i)| !i.is_empty()) else { return };
    let t = list_template(mtm, query.trim(), &items, false);
    // SAFETY: main thread, our template.
    unsafe { push(&controller, &t) };
}

/// What plays with no signal, and whether the rest shows (blocking: off the
/// main thread).
fn offline_view(app: &AppHandle<Wry>, db: &DbHandle) -> Offline {
    Offline { kept: db.read(Kept::read).unwrap_or_default(), only: offline_only(app) }
}

/// A list showing in the car, handed to a background task and back; it is
/// only touched on the main thread.
struct ShowingList(Retained<CPListTemplate>);
// SAFETY: taken on the main thread and only used there again (inside
// `run_on_main_thread`); the task in between just carries it.
unsafe impl Send for ShowingList {}

/// Reads a page of a list off the main thread, then shows it there: pushed,
/// or (`turn`: another page of the list showing, laid out for that many
/// rows) in place of that one, so turning pages never goes deeper than the
/// car allows.
fn open_list(app: &AppHandle<Wry>, which: &CarList, page: usize, turn: Option<usize>) {
    let app = app.clone();
    let which = which.clone();
    let offline = REACH.with(Cell::get) == Some(Reach::Unreachable);
    let mtm = MainThreadMarker::new();
    // Read on the main thread (list handlers run there).
    let now = mtm.map_or(super::LIST_SHORT, room);
    let (page, room) = turn.map_or((page, now), |laid_out| super::turned_to(page, laid_out, now));
    // The list whose Older, Newer, More or letter row was picked: the one
    // showing now. Only it gets the new page.
    let showing = match (turn, mtm) {
        (Some(_), Some(_)) => CAR
            .with(|c| c.borrow().clone())
            // SAFETY: main thread.
            .and_then(|c| unsafe { c.topTemplate() })
            .and_then(|t| t.downcast::<CPListTemplate>().ok())
            .map(ShowingList),
        _ => None,
    };
    tauri::async_runtime::spawn_blocking(move || {
        let db = app.state::<DbHandle>();
        let view = View {
            liked_min: crate::settings::load(&db).liked_min_rating(),
            room,
            offline: offline.then(|| offline_view(&app, &db)),
        };
        let items = db.read(|c| super::page(c, &which, &view, page)).unwrap_or_else(|e| {
            tracing::warn!("CarPlay list not read: {e}");
            Vec::new()
        });
        let marks = db.read(|c| super::explicit_rows(c, &items)).unwrap_or_default();
        let _ = app.run_on_main_thread(move || {
            EXPLICIT.with(|e| *e.borrow_mut() = marks);
            let Some(controller) = CAR.with(|c| c.borrow().clone()) else { return };
            let Some(mtm) = MainThreadMarker::new() else { return };
            if turn.is_some() {
                // Gone back from it while the page was read: leave the
                // list showing now alone.
                let Some(ShowingList(list)) = showing else { return };
                // SAFETY: main thread.
                let top = unsafe { controller.topTemplate() };
                let list_t: &CPTemplate = &list;
                if !top.is_some_and(|t| std::ptr::eq(&*t, list_t)) {
                    return;
                }
                let sections = list_sections(mtm, &plain_section(&items), false);
                // SAFETY: main thread, sections we own.
                unsafe { list.updateSections(&NSArray::from_retained_slice(&sections)) };
                return;
            }
            let t = list_template(mtm, which.title(), &items, false);
            // SAFETY: main thread, our template.
            unsafe { push(&controller, &t) };
        });
    });
}

fn show_now_playing() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let Some(controller) = CAR.with(|c| c.borrow().clone()) else { return };
    // SAFETY: the shared Now Playing template, pushed on the main thread.
    unsafe {
        let np = CPNowPlayingTemplate::sharedTemplate(mtm);
        let np: Retained<CPTemplate> = Retained::into_super(np);
        push(&controller, &np);
    }
}
