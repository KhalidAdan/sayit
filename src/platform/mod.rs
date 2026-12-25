//! The platform seam. Every OS-specific behavior in sayit lives behind
//! `trait Platform`, implemented once per OS by a backend struct. This file
//! is the ONLY place a platform `#[cfg]` may appear — CI enforces it with a
//! grep tripwire (exceptions: `#[cfg(test)]` anywhere, main.rs's
//! `windows_subsystem` attribute, and Cargo.toml target tables).
//!
//! Porting sayit to a new OS starts here: write `pub struct NewBackend;`,
//! `impl Platform for NewBackend {}`, and the compiler hands you the
//! complete checklist of what the OS must answer. Items with default
//! bodies are honest no-ops most platforms won't need; everything else is
//! a real seam with a real divergence behind it.

use crate::engine::Engine;
use crate::inject::InjectTiming;
use crate::settings::Settings;
use crate::App;
use std::future::Future;
use std::path::PathBuf;
use std::process::{Child, Command};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub type Current = windows::WindowsBackend;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub type Current = linux::LinuxBackend;

pub trait Platform: Send + Sync + Sized + 'static {
    // ───────── process bootstrap (associated: runs before any window) ─────────

    /// Environment fixups before the windowing starts. Linux picks X11
    /// under GNOME Wayland so the pill can be positioned; Windows needs
    /// nothing.
    fn pre_launch() {}

    /// A/B self-update rollback state machine, first thing. Linux restores
    /// the preserved binary when a staged update never reached
    /// `mark_update_healthy`; Windows' installer path needs nothing.
    fn update_preflight() -> Result<(), String> {
        Ok(())
    }

    /// First claim wins: returns false when another sayit already runs. A
    /// second process must never race the sidecar, the updater, the
    /// clipboard or the event-device listener.
    fn acquire_single_instance() -> bool;

    /// Construct the backend, starting any long-lived workers. Linux spawns
    /// the uinput + clipboard worker thread here; Windows only reserves the
    /// tray-handle slot.
    fn init() -> Result<Self, String>;

    // ───────── static data (associated) ─────────

    /// How the user triggers dictation, for the tray's idle line. Owned,
    /// not static: on Windows it names whichever key the user picked, and
    /// `Event::TriggerChanged` carries the new hint when they pick another.
    fn trigger_hint() -> String;

    /// Whether this OS requires the first-run bootstrap window. Existing
    /// installs on platforms that answer `false` must never acquire
    /// onboarding.
    fn needs_setup() -> bool;

    /// The managed per-user data dir, WITHOUT the `SAYIT_DATA_DIR` override
    /// (paths.rs applies that first).
    fn data_dir() -> PathBuf;

    /// The speech engines this OS can run, best first. sayit runs the first
    /// one whose program and model are both on disk (engine.rs). Windows
    /// prefers Nano and falls back to Whisper; Linux runs Whisper until
    /// Nano's build and signed download exist there.
    fn engines() -> &'static [Engine];

    /// An engine program's file name here (`crispasr.exe`,
    /// `whisper-server`, …).
    fn sidecar_exe_name(engine: Engine) -> &'static str;

    /// Repo/installed-layout search list for an engine's program, for
    /// `paths::find_from`, as forward-slash relative paths.
    fn sidecar_candidates(engine: Engine) -> &'static [&'static str];

    // ───────── injection ─────────

    /// The blocking paste (callers run it on a blocking thread). Windows:
    /// clipboard save → set (kept out of Win+V history) → settle (stretched
    /// only while Shift/Alt/Win is held) → one SendInput Ctrl+V → restore on
    /// a detached thread, only if the clipboard is still ours (paste.rs).
    /// Linux: round-trip to the worker thread that owns the uinput device
    /// and the Wayland clipboard.
    fn inject(&self, text: &str) -> Result<InjectTiming, String>;

    // ───────── sidecar process ─────────

    /// Pre-spawn Command mutation. Windows hides the console window; Linux
    /// ties the child's fate to ours with PDEATHSIG.
    fn configure_sidecar(&self, command: &mut Command);

    /// Post-spawn hook with the live Child. Windows assigns it to the
    /// kill-on-close job object; Linux already made its arrangements in
    /// `configure_sidecar`.
    fn on_sidecar_spawned(&self, child: &Child) {
        let _ = child;
    }

    // ───────── startup policy & setup ─────────

    /// The boot decision. Windows reaps stale engines and starts the
    /// sidecar; Linux gates on `setup_complete` and may show the setup
    /// window instead.
    fn start_normal(&self, app: &App);

    /// Diagnostics: can we hear the trigger key? (ok, human-readable detail)
    fn keyboard_probe(&self) -> (bool, String);

    /// Diagnostics: can we type into the focused window? (ok, detail)
    fn injection_probe(&self) -> (bool, String);

    /// Diagnostics: where the engine and model live, for display.
    fn engine_model_paths(&self) -> (PathBuf, PathBuf);

    /// First-run bootstrap: probe hardware, fetch companions, warm the
    /// engine. Platforms without a bootstrap return Err — the setup window
    /// never shows there, so the answer is a contract statement, not UX.
    fn setup_begin(&self, app: App) -> impl Future<Output = Result<(), String>> + Send;

    /// Commit setup: start the trigger, persist `setup_complete`, hide the
    /// window. Platforms without a bootstrap have nothing to commit.
    fn setup_finish(&self, app: &App) -> Result<(), String> {
        let _ = app;
        Ok(())
    }

    /// The setup window's "test typing" button.
    fn setup_test_injection(&self) -> Result<InjectTiming, String> {
        Err("injection test unavailable on this platform".into())
    }

    // ───────── self-update ─────────

    /// Fire-and-forget: check for an update (update.rs) and install it.
    /// Windows runs the release's installer, Linux stages an A/B binary swap.
    fn start_update_check(&self, app: &App);

    /// Clear the update-pending marker once a boot survived. Linux-only
    /// machinery; the default no-op is correct wherever updates install
    /// atomically.
    fn mark_update_healthy() {}

    // ───────── tray ─────────

    /// Build the tray and stash its handles in the backend. Windows uses
    /// RUNE's native tray; Linux publishes a StatusNotifierItem over D-Bus.
    fn build_tray(&self, app: &App, saved: &Settings) -> Result<(), String>;

    /// Live status line + tooltip update.
    fn set_tray_status(&self, text: &str);
}
