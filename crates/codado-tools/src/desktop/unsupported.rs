//! Platforms without a desktop backend (macOS and the BSDs; Windows and Linux X11 have one).

use super::backend::Backend;

pub fn unavailable() -> Option<String> {
    Some(format!("there is no desktop backend for {} yet (Windows and Linux X11 only)", std::env::consts::OS))
}

pub fn hotkey_label() -> Option<String> {
    None
}

pub fn resolve_app_name(_name: &str) -> Option<String> {
    None
}

pub async fn run<R: Send + 'static>(_f: impl FnOnce(&mut dyn Backend) -> R + Send + 'static) -> Result<R, String> {
    Err(unavailable().unwrap_or_default())
}
