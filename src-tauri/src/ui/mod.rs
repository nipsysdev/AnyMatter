pub(crate) mod main_window;
#[cfg(target_os = "macos")]
pub(crate) mod tray;

pub(crate) const TRAY_ID: &str = "tray";
