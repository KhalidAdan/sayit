//! Start sayit at login. The entry's name and command are the ones every
//! earlier sayit wrote, so a choice made there still counts here.

use auto_launch::{AutoLaunch, AutoLaunchBuilder};

fn entry() -> Result<AutoLaunch, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    AutoLaunchBuilder::new()
        .set_app_name("sayit")
        .set_app_path(&exe.display().to_string())
        .build()
        .map_err(|e| e.to_string())
}

pub fn is_enabled() -> bool {
    entry().is_ok_and(|entry| entry.is_enabled().unwrap_or(false))
}

/// Flip it. Returns where it landed, which the tray draws.
pub fn toggle() -> bool {
    let flip = entry().and_then(|entry| {
        if entry.is_enabled().unwrap_or(false) {
            entry.disable()
        } else {
            entry.enable()
        }
        .map_err(|e| e.to_string())
    });
    if let Err(e) = flip {
        eprintln!("[sayit] autostart toggle failed: {e}");
    }
    is_enabled()
}
