//! Whether the app is in the foreground. On the phone, music keeps the app
//! running with the screen off, and so would every background check; the
//! non-essential ones (file checks, analysis, tag scans, release radar, the
//! doctor, Lidarr catch-up, sound ID) wait in [`settled`] while the app is
//! in the background, and carry on the moment it comes back. Playback,
//! scrobbling and the server timeline never wait. On a computer the app
//! always counts as in the foreground.
//!
//! They also wait while the app is still opening ([`opening`] until
//! [`opened`]): the first seconds belong to getting Home on screen.

use std::sync::OnceLock;

use tokio::sync::watch;

fn channel() -> &'static watch::Sender<bool> {
    static TX: OnceLock<watch::Sender<bool>> = OnceLock::new();
    TX.get_or_init(|| watch::channel(true).0)
}

/// The app moved to the foreground (`true`) or the background.
pub fn set(foreground: bool) {
    channel().send_if_modified(|v| std::mem::replace(v, foreground) != foreground);
}

/// Follow the app moving to the foreground and back.
pub fn subscribe() -> watch::Receiver<bool> {
    channel().subscribe()
}

pub fn is_foreground() -> bool {
    *channel().borrow()
}

/// Whether the app has opened. True unless [`opening`] says otherwise, so
/// tests and the server helper never wait.
fn open_channel() -> &'static watch::Sender<bool> {
    static TX: OnceLock<watch::Sender<bool>> = OnceLock::new();
    TX.get_or_init(|| watch::channel(true).0)
}

/// Longest the background work waits for Home to show. The page may never
/// say so: started by the car, or a page that failed.
pub const OPENING_MAX: std::time::Duration = std::time::Duration::from_secs(8);

/// The app is starting: background work waits for [`opened`].
pub fn opening() {
    open_channel().send_replace(false);
}

/// Home is on screen (or it took too long to wait for).
pub fn opened() {
    open_channel().send_if_modified(|v| !std::mem::replace(v, true));
}

/// Waits until the app has opened.
pub async fn wait_opened() {
    let mut rx = open_channel().subscribe();
    let _ = rx.wait_for(|open| *open).await;
}

/// Returns at once in the foreground with the app open; while it's still
/// opening or in the background, waits until it's there.
pub async fn settled() {
    wait_opened().await;
    let mut rx = channel().subscribe();
    let _ = rx.wait_for(|fg| *fg).await;
}

/// Follows iOS's own notifications. Call once at startup, on any thread.
#[cfg(target_os = "ios")]
pub fn watch_app_state() {
    use block2::RcBlock;
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::NSString;

    // SAFETY: NSNotificationCenter's block observer API with UIKit's
    // notification names; the blocks only flip an atomic-backed channel and
    // the observers live for the app's life.
    unsafe {
        let Some(center_class) = AnyClass::get(c"NSNotificationCenter") else { return };
        let center: *mut AnyObject = msg_send![center_class, defaultCenter];
        if center.is_null() {
            return;
        }
        for (name, fg) in [
            ("UIApplicationDidEnterBackgroundNotification", false),
            ("UIApplicationWillEnterForegroundNotification", true),
        ] {
            let block = RcBlock::new(move |_note: *mut AnyObject| {
                tracing::debug!(foreground = fg, "app state");
                set(fg);
            });
            let observer: *mut AnyObject = msg_send![center,
                addObserverForName: &*NSString::from_str(name),
                object: std::ptr::null::<AnyObject>(),
                queue: std::ptr::null::<AnyObject>(),
                usingBlock: &*block];
            // Kept for the app's life.
            let _ = objc2::rc::Retained::retain(observer);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests share the app's one state, so they take turns.
    static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    async fn background_work_waits_for_the_app_to_open() {
        let _turn = TURN.lock().await;
        opening();
        let waiting = tokio::spawn(settled());
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(!waiting.is_finished(), "waits while the app is opening");
        opened();
        tokio::time::timeout(std::time::Duration::from_secs(1), waiting).await.unwrap().unwrap();
        // Open: no wait at all.
        tokio::time::timeout(std::time::Duration::from_millis(50), wait_opened()).await.unwrap();
    }

    #[tokio::test]
    async fn background_work_waits_for_the_foreground() {
        let _turn = TURN.lock().await;
        set(false);
        assert!(!is_foreground());
        let waiting = tokio::spawn(settled());
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(!waiting.is_finished(), "waits while in the background");
        set(true);
        tokio::time::timeout(std::time::Duration::from_secs(1), waiting).await.unwrap().unwrap();
        // In the foreground it doesn't wait at all.
        tokio::time::timeout(std::time::Duration::from_millis(50), settled()).await.unwrap();
    }
}
