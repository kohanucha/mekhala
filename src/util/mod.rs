//! Utility functions: timestamp, string truncation, logging macros, and the
//! fixed-window counter in [`window`].
//!
//! All functions are safe for wasm ("workers-js") and native test builds;
//! log macros compile to `console_*` calls only on wasm and are no-ops
//! natively.

pub mod window;

use core::sync::atomic::{AtomicBool, Ordering};

/// Whether `log_info!` and `log_debug!` print. Off unless `LOG_INFO` is set,
/// so a flood of routine lines cannot use up the daily log quota that the
/// warnings and errors also need. A frame the relay refuses is routine too:
/// the client gets the reason, and it decides how many it sends. On in unit
/// tests, so coverage runs the lines these macros wrap.
static INFO_LOGS: AtomicBool = AtomicBool::new(cfg!(test));

pub fn info_logs() -> bool {
    INFO_LOGS.load(Ordering::Relaxed)
}

pub fn set_info_logs(on: bool) {
    INFO_LOGS.store(on, Ordering::Relaxed);
}

/// Current time as seconds since the Unix epoch.
pub fn now() -> u64 {
    #[cfg(target_arch = "wasm32")]
    {
        worker::Date::now().as_millis() / 1000
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => d.as_secs(),
            Err(_) => 0,
        }
    }
}

/// Longest free text (a reason, a parse error) a log line repeats. That text
/// can quote what the client sent, so the client must not decide its size.
pub const LOG_TEXT_BYTES: usize = 120;

/// Truncates `s` to at most `len` bytes for log display, snapping down to
/// the nearest UTF-8 character boundary.
///
/// Callers use it for hex identifiers and other ASCII strings, where the
/// argument is a byte budget exactly as measured by `s.len()`.
pub fn short(s: &str, len: usize) -> &str {
    if s.len() <= len {
        return s;
    }
    // Walk forward to the last character boundary at or below `len`.
    let mut end = 0;
    for (idx, _) in s.char_indices() {
        if idx > len {
            break;
        }
        end = idx;
    }
    &s[..end]
}

#[macro_export]
macro_rules! log_info {
    ($($arg:tt)*) => {
        if $crate::util::info_logs() {
            #[cfg(target_arch = "wasm32")]
            { worker::console_log!($($arg)*); }
            #[cfg(not(target_arch = "wasm32"))]
            { let _ = format_args!($($arg)*); }
        }
    };
}

#[macro_export]
macro_rules! log_debug {
    ($($arg:tt)*) => {
        if $crate::util::info_logs() {
            #[cfg(target_arch = "wasm32")]
            { worker::console_debug!($($arg)*); }
            #[cfg(not(target_arch = "wasm32"))]
            { let _ = format_args!($($arg)*); }
        }
    };
}

#[macro_export]
macro_rules! log_warn {
    ($($arg:tt)*) => {
        #[cfg(target_arch = "wasm32")]
        { worker::console_warn!($($arg)*); }
        #[cfg(not(target_arch = "wasm32"))]
        { let _ = format_args!($($arg)*); }
    };
}

#[macro_export]
macro_rules! log_error {
    ($($arg:tt)*) => {
        #[cfg(target_arch = "wasm32")]
        { worker::console_error!($($arg)*); }
        #[cfg(not(target_arch = "wasm32"))]
        { let _ = format_args!($($arg)*); }
    };
}

#[cfg(test)]
#[path = "util_test.rs"]
mod util_test;
