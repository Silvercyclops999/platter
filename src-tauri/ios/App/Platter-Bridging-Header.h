// What the app's Swift code calls in the Rust core.
#pragma once

#include <stdbool.h>
#include <stdint.h>

/// A widget or Control Center button (codes in PlatterCommand). Defined in
/// src-tauri/src/platform/ios_widgets.rs. False for a code it doesn't know.
bool platter_widget_command(uint8_t code);

/// A request from the Apple Watch app, as JSON; the answer as JSON, to be
/// freed with platter_watch_free. Defined in
/// src-tauri/src/platform/apple_watch_ios.rs. Never call it on the main thread.
char *platter_watch_request(const char *json);
void platter_watch_free(char *answer);
/// The session with the watch came up: what's playing is sent afresh.
void platter_watch_reset(void);
/// A file transfer to the watch failed: the songs left are sent again.
void platter_watch_kick(void);
/// A song reached the watch (its id).
void platter_watch_sent(const char *id);
