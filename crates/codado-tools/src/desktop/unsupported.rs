//! Platforms without a desktop backend (macOS and the BSDs; Windows and Linux X11 have one).

use super::backend::{Backend, WindowInfo};

pub fn unavailable() -> Option<String> {
    Some(format!("there is no desktop backend for {} yet (Windows and Linux X11 only)", std::env::consts::OS))
}

pub fn hotkey_label() -> Option<String> {
    None
}

pub fn resolve_app_name(_name: &str) -> Option<String> {
    None
}

/// The windows on the screen, top first (`None`: they cannot be listed here).
pub fn list_windows() -> Option<Vec<WindowInfo>> {
    None
}

/// Hides the indicator (there is none here).
pub fn hide_indicator() {}

pub async fn run<R: Send + 'static>(_f: impl FnOnce(&mut dyn Backend) -> R + Send + 'static) -> Result<R, String> {
    Err(unavailable().unwrap_or_default())
}
