/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */

/// Print a message (with implicit newline). This should be used for all
/// skymrp output that isn't coming from the app itself.
///
/// Prefer use [log] or [log_dbg] for errors and warnings during emulation.
macro_rules! echo {
    ($($arg:tt)+) => {
        {
            #[cfg(feature = "embedded")]
            $crate::log::forward(format_args!($($arg)+));
            #[cfg(all(target_os = "android", not(feature = "embedded")))]
            sdl2::log::log(&format!($($arg)+));
            #[cfg(all(not(target_os = "android"), not(feature = "embedded")))]
            eprintln!($($arg)+);
        }
    };
    () => {
        {
            #[cfg(all(target_os = "android", not(feature = "embedded")))]
            sdl2::log::log("");
            #[cfg(not(all(target_os = "android", not(feature = "embedded"))))]
            eprintln!("");
        }
    }
}

/// Prints a log message unconditionally. Use this for errors or warnings.
///
/// The message is prefixed with the module path, so it is clear where it comes
/// from.
macro_rules! log {
    ($($arg:tt)+) => {
        echo!("{}: {}", module_path!(), format_args!($($arg)+));
    }
}

/// Like [log], but prints the message only if debugging is enabled for the
/// module where it is used. This can be used for verbose things only needed
/// when debugging.
macro_rules! log_dbg {
    ($($arg:tt)+) => {
        if $crate::log::ENABLED_MODULES.contains(&module_path!()) {
            log!($($arg)*);
        }
    }
}

pub const ENABLED_MODULES: &[&str] = &[];

#[cfg(feature = "embedded")]
static SINK: std::sync::OnceLock<fn(&str)> = std::sync::OnceLock::new();
/// Install once, before starting workers. Sink must not panic or call the core.
#[cfg(feature = "embedded")]
pub fn set_log_sink(sink: fn(&str)) -> bool { SINK.set(sink).is_ok() }
#[cfg(feature = "embedded")]
pub(crate) fn forward(message: std::fmt::Arguments<'_>) {
    if let Some(sink) = SINK.get() {
        sink(&message.to_string());
    } else {
        #[cfg(not(target_os = "vita"))]
        eprintln!("{message}");
    }
}
