//! A link that starts the iPhone app. With window scenes, iOS hands the
//! link that launched the app to the scene's `willConnect` (in its
//! connection options), and only later links to `openURLContexts`. tao reads
//! only the second, so a link tapped while Platter wasn't running opened
//! Home. This wraps tao's `willConnect` once to pass launch links on to its
//! own `openURLContexts`, which reports them like any other link.

use std::sync::OnceLock;

use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{msg_send, sel};

/// tao's own `scene:willConnectToSession:options:`.
static ORIGINAL: OnceLock<Imp> = OnceLock::new();

type WillConnect = extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *mut AnyObject);

extern "C-unwind" fn will_connect(this: *mut AnyObject, cmd: Sel, scene: *mut AnyObject, session: *mut AnyObject, options: *mut AnyObject) {
    if let Some(original) = ORIGINAL.get() {
        // SAFETY: the kept original has exactly this signature.
        unsafe {
            let f: WillConnect = std::mem::transmute(*original);
            f(this, cmd, scene, session, options);
        }
    }
    if this.is_null() || scene.is_null() || options.is_null() {
        return;
    }
    // SAFETY: main thread (UIKit calls willConnect there); `options` is a
    // UISceneConnectionOptions, whose URLContexts is an NSSet of
    // UIOpenURLContext, exactly what openURLContexts takes.
    unsafe {
        let contexts: *mut AnyObject = msg_send![options, URLContexts];
        let Some(set) = contexts.as_ref() else { return };
        let count: usize = msg_send![set, count];
        let answers: bool = msg_send![this, respondsToSelector: sel!(scene:openURLContexts:)];
        if count > 0 && answers {
            tracing::info!("app started from a link");
            let _: () = msg_send![this, scene: scene, openURLContexts: contexts];
        }
    }
}

/// Called with each window scene's delegate class as UIKit sets it up,
/// before that scene connects. Wraps tao's class once.
pub fn on_scene_delegate_class(class: *const AnyClass) {
    let Some(tao) = AnyClass::get(c"TaoSceneDelegate") else { return };
    if !std::ptr::eq(class, tao) || ORIGINAL.get().is_some() {
        return;
    }
    // SAFETY: swaps one method for a function of the same shape that calls
    // the kept original; on the main thread, before the scene connects.
    unsafe {
        let ours: Imp = std::mem::transmute(will_connect as WillConnect);
        if let Some(original) = objc2::ffi::class_replaceMethod(
            tao as *const AnyClass as *mut AnyClass,
            sel!(scene:willConnectToSession:options:),
            ours,
            c"v@:@@@".as_ptr(),
        ) {
            let _ = ORIGINAL.set(original);
        }
    }
}
