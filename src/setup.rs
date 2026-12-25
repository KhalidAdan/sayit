//! First-run bootstrap and reusable diagnostics — the OS-free half. The
//! window is ui/setup.rs; what the probes actually check (evdev, uinput,
//! downloads) is the platform backend's business. The first failure gets a
//! focused window; after completion, failures stay in the tray unless the
//! user explicitly opens Diagnostics.

use crate::platform::{self, Platform};
use crate::App;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

#[derive(Default)]
pub struct SetupState {
    pub(crate) running: AtomicBool,
    pub(crate) ready: AtomicBool,
    pub(crate) error: Mutex<Option<String>>,
}

/// One probe's answer: did it pass, and the detail to show.
#[derive(Clone, Debug)]
pub struct Check {
    pub ok: bool,
    pub detail: String,
}

/// This machine, as the setup window describes it.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub first_run: bool,
    pub running: bool,
    pub ready: bool,
    pub keyboard: Check,
    pub typing: Check,
    pub microphone: Check,
    pub assets_ok: bool,
    pub model_path: String,
    pub error: Option<String>,
}

/// How far a first-run download has come.
#[derive(Clone, Copy, Debug)]
pub struct Progress {
    pub asset: &'static str,
    pub downloaded: u64,
    pub total: u64,
    pub phase: &'static str,
}

/// Has first-run setup yet to happen on this machine?
pub fn required() -> bool {
    platform::Current::needs_setup() && !crate::settings::load().setup_complete
}

/// Probe the machine. Opens devices, so never on the UI thread.
pub fn snapshot(app: &App) -> Snapshot {
    let check = |(ok, detail)| Check { ok, detail };
    let microphones = crate::capture::list_inputs();
    let (_, model) = app.platform.engine_model_paths();
    Snapshot {
        first_run: required(),
        running: app.setup.running.load(Ordering::Relaxed),
        ready: app.setup.ready.load(Ordering::Relaxed),
        keyboard: check(app.platform.keyboard_probe()),
        typing: check(app.platform.injection_probe()),
        microphone: if microphones.is_empty() {
            check((false, "no microphone found".into()))
        } else {
            check((true, microphones.join(", ")))
        },
        assets_ok: crate::sidecar::locate().is_ok(),
        model_path: model.display().to_string(),
        error: app.setup.error.lock().unwrap().clone(),
    }
}
