//! iPhone glue for the widgets (see `widgets.rs`): the folder shared with
//! them, asking iOS to redraw them, and the entry point their buttons call.
//!
//! The redraw lives in Swift (`PlatterWidgetsBridge` in src-tauri/ios/App),
//! because WidgetKit has no Objective-C interface. It is looked up by name,
//! so a build made without the widgets still runs: the widgets just aren't there.

use std::path::PathBuf;

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::msg_send;
use objc2_foundation::NSString;

use super::widgets::{APP_GROUP, REMOTE};

/// The App Group folder, or None when the app was signed without it.
pub fn shared_dir() -> Option<PathBuf> {
    // SAFETY: NSFileManager is looked up by name and sent its documented
    // class method and getter; containerURLFor... returns nil when the
    // app has no such group, and NSURL's path is an NSString.
    unsafe {
        let class = AnyClass::get(c"NSFileManager")?;
        let manager: Option<Retained<AnyObject>> = msg_send![class, defaultManager];
        let manager = manager?;
        let group = NSString::from_str(APP_GROUP);
        let url: Option<Retained<AnyObject>> = msg_send![&*manager, containerURLForSecurityApplicationGroupIdentifier: &*group];
        let path: Option<Retained<NSString>> = msg_send![&*url?, path];
        Some(PathBuf::from(path?.to_string()))
    }
}

/// Asks iOS to redraw the widgets and the Control Center buttons.
pub fn reload() {
    // SAFETY: the Swift class is looked up by name and sent its one class
    // method, which takes and returns nothing.
    unsafe {
        let Some(class) = AnyClass::get(c"PlatterWidgetsBridge") else { return };
        let _: () = msg_send![class, reloadAll];
    }
}

/// A widget or Control Center button, from the app's Swift side. The codes
/// are in `widgets::command_for`. Returns false for one it doesn't know.
#[unsafe(no_mangle)]
pub extern "C" fn platter_widget_command(code: u8) -> bool {
    REMOTE.lock().press(code)
}
