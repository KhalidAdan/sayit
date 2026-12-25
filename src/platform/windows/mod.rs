//! The Windows backend: sayit's birthplace. A global shortcut for the
//! trigger (an F key the user picks; see trigger.rs), SendInput Ctrl+V for
//! the paste, a job object so the engine cannot outlive the key, the native
//! tray, and the release's own installer for updates.

mod engine;
mod paste;
mod tray;
mod trigger;
mod update;

use crate::engine::Engine;
use crate::inject::InjectTiming;
use crate::platform::Platform;
use crate::settings::Settings;
use crate::App;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::Mutex;

pub struct WindowsBackend {
    /// Populated by `build_tray`.
    tray: Mutex<Option<tray::Tray>>,
}

impl Platform for WindowsBackend {
    /// One sayit per machine. A named mutex is the classic Windows answer;
    /// the handle is deliberately leaked so the claim lasts exactly as long
    /// as the process.
    fn acquire_single_instance() -> bool {
        use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
        use windows_sys::Win32::System::Threading::CreateMutexW;
        let name: Vec<u16> = "Local\\sayit-single-instance\0".encode_utf16().collect();
        unsafe {
            let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            handle.is_null() || GetLastError() != ERROR_ALREADY_EXISTS
        }
    }

    fn init() -> Result<Self, String> {
        Ok(Self {
            tray: Mutex::new(None),
        })
    }

    fn trigger_hint() -> String {
        trigger::hint()
    }

    /// Existing Windows installs must never acquire onboarding.
    fn needs_setup() -> bool {
        false
    }

    fn data_dir() -> PathBuf {
        let root = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        root.join("sayit")
    }

    fn engines() -> &'static [Engine] {
        &[Engine::Nano, Engine::Whisper]
    }

    fn sidecar_exe_name(engine: Engine) -> &'static str {
        match engine {
            Engine::Nano => "crispasr.exe",
            Engine::Whisper => "whisper-server.exe",
        }
    }

    fn sidecar_candidates(engine: Engine) -> &'static [&'static str] {
        match engine {
            // The CUDA 13 build from CrispASR's GitHub release, unzipped
            // as-is: the exe needs the CUDA DLLs that sit beside it.
            Engine::Nano => &[
                "sidecar/crispasr/crispasr.exe",
                "sidecar/crispasr/crispasr-windows-x86_64-cuda13/crispasr.exe",
            ],
            Engine::Whisper => &[
                "sidecar/whisper-server.exe",
                "sidecar/whisper-cublas/Release/whisper-server.exe",
            ],
        }
    }

    fn inject(&self, text: &str) -> Result<InjectTiming, String> {
        paste::inject(text)
    }

    fn configure_sidecar(&self, command: &mut Command) {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    fn on_sidecar_spawned(&self, child: &Child) {
        engine::assign_to_job(child);
    }

    fn start_normal(&self, app: &App) {
        trigger::claim_saved(app);
        // A previous sayit that died uncleanly may have left its engine
        // behind, still holding VRAM and port 8642. Clear it before
        // spawning ours, or we'd run two (docs/sidecar.md). Every engine
        // this OS can run is checked: the last run may have used the other.
        for &kind in Self::engines() {
            engine::reap_stale(kind);
        }
        if let Err(e) = crate::sidecar::launch(app) {
            eprintln!("[sayit] engine failed: {e}");
            self.set_tray_status("engine failed — check logs");
        }
    }

    /// Static answers, preserved verbatim from the pre-platform setup
    /// screen; Windows never shows that screen. Honest probing (e.g. "is
    /// the trigger key claimed?") is future work.
    fn keyboard_probe(&self) -> (bool, String) {
        (true, "Windows global shortcut".into())
    }

    fn injection_probe(&self) -> (bool, String) {
        (true, "Windows SendInput".into())
    }

    fn engine_model_paths(&self) -> (PathBuf, PathBuf) {
        crate::sidecar::locate()
            .map(|found| (found.exe, found.model))
            .unwrap_or_default()
    }

    async fn setup_begin(&self, _app: App) -> Result<(), String> {
        Err("setup bootstrap is only needed on Linux".into())
    }

    fn start_update_check(&self, app: &App) {
        crate::spawn(update::check_and_install(app.clone()));
    }

    fn build_tray(&self, app: &App, saved: &Settings) -> Result<(), String> {
        *self.tray.lock().unwrap() = Some(tray::build(app, saved)?);
        Ok(())
    }

    fn set_tray_status(&self, text: &str) {
        if let Some(tray) = self.tray.lock().unwrap().as_mut() {
            tray.set_status(text);
        }
    }
}
