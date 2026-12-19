mod dispatcher;
mod display_connection;
// EVERYFILE PATCH: file lists on the clipboard (see EVERYFILE-PATCH.md).
#[cfg(any(feature = "wayland", feature = "x11"))]
mod file_clipboard;
mod headless;
mod keyboard;
mod platform;
#[cfg(any(feature = "wayland", feature = "x11"))]
mod power;
mod system_notifications;
#[cfg(any(feature = "wayland", feature = "x11"))]
mod text_system;
#[cfg(feature = "wayland")]
mod wayland;
#[cfg(feature = "x11")]
mod x11;

#[cfg(any(feature = "wayland", feature = "x11"))]
mod xdg_desktop_portal;

pub use dispatcher::*;

// EVERYFILE PATCH: an XDG activation token received from another process (a second launch
// of the app, or the StartupId of a D-Bus FileManager1 call). The next window opened, or the
// next window activated, uses it instead of the startup token or a token of its own, so the
// compositor lets it take focus. Only Wayland uses it; it is ignored on X11.
static HANDED_ACTIVATION_TOKEN: parking_lot::Mutex<Option<String>> =
    parking_lot::Mutex::new(None);

/// Hands the app a token for its next window to open or activate (EVERYFILE PATCH).
pub fn hand_activation_token(token: String) {
    *HANDED_ACTIVATION_TOKEN.lock() = (!token.is_empty()).then_some(token);
}

#[allow(dead_code)]
pub(crate) fn take_handed_activation_token() -> Option<String> {
    HANDED_ACTIVATION_TOKEN.lock().take()
}

// EVERYFILE PATCH: tokens for programs the app starts itself (TRD OPN-6). The app passes the
// URL from `activation_token_request` to `App::open_url`; on Wayland the token GPUI requests
// for that "URL" is sent to the receiver instead of opening anything. Elsewhere, or when the
// compositor gives none, the sender is dropped and nothing is opened either.
const TOKEN_REQUEST_SCHEME: &str = "x-everyfile-token:";
static TOKEN_REQUESTS: parking_lot::Mutex<Vec<(u64, std::sync::mpsc::Sender<String>)>> =
    parking_lot::Mutex::new(Vec::new());
static NEXT_TOKEN_REQUEST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A URL to pass to `App::open_url`, and where the activation token for it arrives
/// (EVERYFILE PATCH).
pub fn activation_token_request() -> (String, std::sync::mpsc::Receiver<String>) {
    let id = NEXT_TOKEN_REQUEST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (tx, rx) = std::sync::mpsc::channel();
    let mut waiting = TOKEN_REQUESTS.lock();
    // Requests nobody answered (no Wayland, no recent input) are not kept for long.
    if waiting.len() > 64 {
        waiting.remove(0);
    }
    waiting.push((id, tx));
    (format!("{TOKEN_REQUEST_SCHEME}{id}"), rx)
}

/// The request id in a URL from `activation_token_request`, if it is one.
pub(crate) fn token_request_id(uri: &str) -> Option<u64> {
    uri.strip_prefix(TOKEN_REQUEST_SCHEME)?.parse().ok()
}

/// Answers a token request; `None` drops it.
pub(crate) fn answer_token_request(id: u64, token: Option<String>) {
    let mut waiting = TOKEN_REQUESTS.lock();
    if let Some(ix) = waiting.iter().position(|(i, _)| *i == id) {
        let (_, tx) = waiting.remove(ix);
        if let Some(t) = token {
            let _ = tx.send(t);
        }
    }
}
pub(crate) use display_connection::{Backend, DisplayConnection, select_backend};
pub(crate) use headless::*;
pub(crate) use keyboard::*;
pub(crate) use platform::*;
#[cfg(any(feature = "wayland", feature = "x11"))]
pub(crate) use text_system::*;
#[cfg(feature = "wayland")]
pub(crate) use wayland::*;
#[cfg(feature = "x11")]
pub(crate) use x11::*;

use std::rc::Rc;

use gpui::WindowingModes;

/// Returns the default platform implementation for the current OS.
///
/// A windowed platform connects to the display server the process environment names, or starts
/// headless when it names none, and can switch between those modes later. A headless platform
/// stays headless.
pub fn current_platform(headless: bool) -> Rc<dyn gpui::Platform> {
    if headless || std::env::var_os("GPUI_HEADLESS").is_some() {
        linux_platform(WindowingModes::HEADLESS)
    } else {
        linux_platform(WindowingModes::all())
    }
}

/// Returns a platform that may switch among `allowed_modes`.
///
/// It starts windowed in the process's own environment, or headless if that names no allowed
/// display server. Set another initial mode with [`gpui::Application::with_windowing`].
pub fn linux_platform(allowed_modes: WindowingModes) -> Rc<dyn gpui::Platform> {
    Rc::new(LinuxPlatform::new(allowed_modes))
}
