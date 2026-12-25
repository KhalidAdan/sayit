//! The Linux backend: evdev in, uinput out, ksni tray, XDG paths, a
//! first-run bootstrap that downloads the engine, and an A/B self-update
//! with rollback. Everything the immutable-distro host needs and nothing
//! the Windows binary has to carry.

mod assets;
mod hotkey;
mod input;
mod single_instance;
mod tray;
mod update;

use crate::engine::Engine;
use crate::inject::InjectTiming;
use crate::platform::Platform;
use crate::settings::Settings;
use crate::{sidecar, ui, App};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

pub struct LinuxBackend {
    /// Channel to the worker thread owning the uinput device and the
    /// long-lived Wayland clipboard.
    input: input::LinuxInput,
    /// The evdev listener may be started from start_normal OR setup_finish;
    /// exactly one may win.
    trigger_started: AtomicBool,
    /// ksni handle — populated by `build_tray`.
    tray: Mutex<Option<ksni::blocking::Handle<tray::SayitTray>>>,
}

impl LinuxBackend {
    fn start_trigger(&self, app: &App) -> Result<(), String> {
        if self.trigger_started.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        match hotkey::start(app) {
            Ok(count) => {
                println!("[sayit] Control gesture listening on {count} keyboard device(s)");
                Ok(())
            }
            Err(e) => {
                self.trigger_started.store(false, Ordering::SeqCst);
                Err(e)
            }
        }
    }
}

impl Platform for LinuxBackend {
    fn pre_launch() {
        // GNOME Wayland intentionally forbids top-level positioning. The pill
        // never takes focus and has a physical place (bottom centre), so the
        // tiny UI runs through XWayland while input/audio remain native.
        if std::env::var_os("DISPLAY").is_some()
            && std::env::var_os("SAYIT_NATIVE_WAYLAND").is_none()
        {
            std::env::set_var("RUNE_UNIX_BACKEND", "x11");
        }
    }

    fn update_preflight() -> Result<(), String> {
        update::preflight()
    }

    fn acquire_single_instance() -> bool {
        single_instance::acquire()
    }

    fn init() -> Result<Self, String> {
        Ok(Self {
            input: input::LinuxInput::start(),
            trigger_started: AtomicBool::new(false),
            tray: Mutex::new(None),
        })
    }

    fn trigger_hint() -> String {
        "double-tap left Ctrl or remapped Caps to dictate".into()
    }

    fn needs_setup() -> bool {
        true
    }

    fn data_dir() -> PathBuf {
        let root = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
            .unwrap_or_else(std::env::temp_dir);
        root.join("dev.khalid.sayit")
    }

    /// Whisper only, for now: Nano needs its own CUDA build in
    /// engine-linux.yml and a signed download in assets.rs before setup can
    /// offer it here.
    fn engines() -> &'static [Engine] {
        &[Engine::Whisper]
    }

    fn sidecar_exe_name(engine: Engine) -> &'static str {
        match engine {
            Engine::Nano => "crispasr",
            Engine::Whisper => "whisper-server",
        }
    }

    fn sidecar_candidates(engine: Engine) -> &'static [&'static str] {
        match engine {
            Engine::Nano => &[],
            Engine::Whisper => &[
                "sidecar/whisper-server",
                "sidecar/whisper-cuda/whisper-server",
                "sidecar/whisper-bin-x64/whisper-server",
            ],
        }
    }

    fn inject(&self, text: &str) -> Result<InjectTiming, String> {
        self.input.inject(text.to_owned())
    }

    fn configure_sidecar(&self, command: &mut Command) {
        use std::os::unix::process::CommandExt;
        // A crashed parent must not leave a server owning the port and VRAM.
        unsafe {
            command.pre_exec(|| {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    fn start_normal(&self, app: &App) {
        single_instance::listen(app);
        if crate::setup::required() {
            self.set_tray_status("setup required — open sayit");
            ui::setup::open(app);
            return;
        }
        if let Err(e) = self.start_trigger(app) {
            *app.setup.error.lock().unwrap() = Some(e.clone());
            self.set_tray_status("keyboard unavailable — Diagnostics…");
            return;
        }
        if !assets::assets_ready() {
            *app.setup.error.lock().unwrap() = Some("engine or model is missing".into());
            self.set_tray_status("engine missing — Diagnostics…");
            return;
        }
        if let Err(e) = sidecar::launch(app) {
            *app.setup.error.lock().unwrap() = Some(e.clone());
            self.set_tray_status("engine failed — Diagnostics…");
        }
    }

    fn keyboard_probe(&self) -> (bool, String) {
        match hotkey::probe() {
            Ok(devices) => (true, devices.join(", ")),
            Err(e) => (false, e),
        }
    }

    fn injection_probe(&self) -> (bool, String) {
        match input::probe_uinput() {
            Ok(()) => (true, "/dev/uinput is writable".into()),
            Err(e) => (false, e),
        }
    }

    fn engine_model_paths(&self) -> (PathBuf, PathBuf) {
        assets::paths()
    }

    async fn setup_begin(&self, app: App) -> Result<(), String> {
        let state = &app.setup;
        if state.running.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        state.ready.store(false, Ordering::Relaxed);
        *state.error.lock().unwrap() = None;

        let result: Result<(), String> = async {
            hotkey::probe()?;
            input::probe_uinput()?;
            if crate::capture::list_inputs().is_empty() {
                return Err("no microphone found".into());
            }
            assets::ensure(&app).await?;
            sidecar::start(&app)?;

            for _ in 0..240 {
                if app.ready.0.load(Ordering::Relaxed) {
                    return Ok(());
                }
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
            Err("engine warmup timed out".into())
        }
        .await;

        state.running.store(false, Ordering::SeqCst);
        state.ready.store(result.is_ok(), Ordering::Relaxed);
        *state.error.lock().unwrap() = result.clone().err();
        result
    }

    fn setup_finish(&self, app: &App) -> Result<(), String> {
        if !app.setup.ready.load(Ordering::Relaxed)
            && !(assets::assets_ready() && app.ready.0.load(Ordering::Relaxed))
        {
            return Err("setup is not ready yet".into());
        }
        self.start_trigger(app)?;
        crate::settings::update(|saved| saved.setup_complete = true);
        self.set_tray_status("ready — double-tap left Ctrl or remapped Caps");
        ui::setup::close(app);
        Ok(())
    }

    fn setup_test_injection(&self) -> Result<InjectTiming, String> {
        self.input.inject("sayit can type here".to_owned())
    }

    fn start_update_check(&self, app: &App) {
        crate::spawn(update::check_and_install(app.clone()));
    }

    fn mark_update_healthy() {
        update::mark_healthy();
    }

    fn build_tray(&self, app: &App, saved: &Settings) -> Result<(), String> {
        *self.tray.lock().unwrap() = Some(tray::build(app, saved)?);
        Ok(())
    }

    fn set_tray_status(&self, text: &str) {
        if let Some(handle) = self.tray.lock().unwrap().as_ref() {
            let text = text.to_owned();
            let _ = handle.update(move |tray| tray.status = text);
        }
    }
}
