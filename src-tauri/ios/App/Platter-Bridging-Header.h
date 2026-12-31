// What the app's Swift code calls in the Rust core.
#pragma once

#include <stdbool.h>
#include <stdint.h>

/// A widget or Control Center button (codes in PlatterCommand). Defined in
/// src-tauri/src/platform/ios_widgets.rs. False for a code it doesn't know.
bool platter_widget_command(uint8_t code);
