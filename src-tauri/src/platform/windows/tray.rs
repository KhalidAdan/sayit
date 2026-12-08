//! The tray: sayit's only permanent visible presence. Status, microphone,
//! trigger key, completion voice, engine policy, autostart, and Quit live
//! here as the key's physical switches rather than a separate settings
//! screen. A downloaded update adds one more item under the status line
//! (update.rs).
//!
//! The status text is driven from the TypeScript coordinator (which owns
//! the state machine) through the `tray_status` command. Rust renders,
//! TS decides — same seam as everything else.

use super::{trigger, update, WindowsBackend};
use std::sync::Arc;
use tauri::menu::{CheckMenuItem, IsMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::{TrayIcon, TrayIconBuilder};
use tauri::{AppHandle, Emitter, Manager, Wry};
use tauri_plugin_autostart::ManagerExt;

use crate::platform::Platform;
use crate::{settings, MicChoice};

/// What `build` leaves in the backend.
pub(super) struct Handles {
    icon: TrayIcon<Wry>,
    status: MenuItem<Wry>,
    menu: Menu<Wry>,
}

impl Handles {
    /// Live status line + tooltip.
    pub(super) fn set_status(&self, text: &str) {
        let _ = self.status.set_text(text);
        let _ = self.icon.set_tooltip(Some(format!("sayit — {text}")));
    }
}

/// Put "Update to vX — restarts sayit" just under the status line, once a
/// download is verified (update.rs). Picking it is the only way an update
/// installs.
pub(super) fn offer_update(
    backend: &WindowsBackend,
    app: &AppHandle,
    version: &str,
) -> tauri::Result<()> {
    // Clone the menu out rather than hold the lock: menu calls from this
    // thread wait on the main thread, which may want the lock for a status.
    let menu = match backend.tray.lock().unwrap().as_ref() {
        Some(handles) => handles.menu.clone(),
        None => return Ok(()),
    };
    let item = MenuItem::with_id(app, "update", update::label(version), true, None::<&str>)?;
    menu.insert(&item, 1)
}

pub(super) fn build(
    backend: &WindowsBackend,
    app: &AppHandle,
    saved: &settings::Settings,
) -> tauri::Result<()> {
    let status = MenuItem::with_id(app, "status", "warming up…", false, None::<&str>)?;

    // Microphone picker: system default plus every input device present at
    // boot, with the persisted choice pre-checked. (A saved mic that's
    // currently unplugged shows nothing checked but stays saved — capture
    // falls back to default until it returns.)
    let mut mic_items = vec![CheckMenuItem::with_id(
        app,
        "mic:",
        "System default",
        true,
        saved.microphone.is_none(),
        None::<&str>,
    )?];
    for name in crate::capture::list_inputs() {
        let chosen = saved.microphone.as_deref() == Some(name.as_str());
        mic_items.push(CheckMenuItem::with_id(
            app,
            format!("mic:{name}"),
            &name,
            true,
            chosen,
            None::<&str>,
        )?);
    }
    let mic_refs: Vec<&dyn IsMenuItem<Wry>> = mic_items
        .iter()
        .map(|i| i as &dyn IsMenuItem<Wry>)
        .collect();
    let mics = Submenu::with_id_and_items(app, "mics", "Microphone", true, &mic_refs)?;

    // Trigger-key picker: F1–F12, the saved choice pre-checked. The tray is
    // built before boot claims the key, so the check reflects the choice;
    // whether the claim worked is the status line's job.
    let saved_key = trigger::saved_key(saved);
    let key_items = trigger::KEYS
        .iter()
        .map(|&key| {
            CheckMenuItem::with_id(
                app,
                format!("key:{key}"),
                key,
                true,
                key == saved_key,
                None::<&str>,
            )
        })
        .collect::<tauri::Result<Vec<_>>>()?;
    let key_refs: Vec<&dyn IsMenuItem<Wry>> = key_items
        .iter()
        .map(|i| i as &dyn IsMenuItem<Wry>)
        .collect();
    let keys = Submenu::with_id_and_items(app, "keys", "Trigger key", true, &key_refs)?;

    // Autostart only makes sense for the built app: enabling it from a dev
    // run would register the debug exe, which needs the vite server to be
    // useful. The toggle works either way; the caveat lives here as a
    // comment and in the docs.
    let autostart_on = app.autolaunch().is_enabled().unwrap_or(false);
    let autostart = CheckMenuItem::with_id(
        app,
        "autostart",
        "Start with Windows",
        true,
        autostart_on,
        None::<&str>,
    )?;

    // Engine override: auto-sleep is the default metabolism; this pins the
    // engine awake for heavy dictation days. The timer lives in the
    // coordinator, so this just reports the toggle upward.
    let keep_awake = CheckMenuItem::with_id(
        app,
        "keepawake",
        "Keep engine awake",
        true,
        saved.keep_awake,
        None::<&str>,
    )?;
    let sounds = app.state::<crate::sounds::Sounds>();
    let completion_available = sounds.accept_available();
    let completion_voice = CheckMenuItem::with_id(
        app,
        "completionvoice",
        if completion_available {
            "Completion voice"
        } else {
            "Completion voice (no sound installed)"
        },
        completion_available,
        sounds.completion_voice(),
        None::<&str>,
    )?;

    // The dictionary: the one piece of sayit that needs a real window —
    // rows of text want a text editor, not a menu.
    let dictionary = MenuItem::with_id(app, "dictionary", "Dictionary…", true, None::<&str>)?;

    let about = MenuItem::with_id(
        app,
        "about",
        "made by the Dream Team — GitHub ↗",
        true,
        None::<&str>,
    )?;
    let quit = MenuItem::with_id(app, "quit", "Quit sayit", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[
            &status,
            &PredefinedMenuItem::separator(app)?,
            &mics,
            &keys,
            &dictionary,
            &completion_voice,
            &keep_awake,
            &autostart,
            &PredefinedMenuItem::separator(app)?,
            &about,
            &quit,
        ],
    )?;

    let tray = TrayIconBuilder::with_id("sayit")
        .icon(
            app.default_window_icon()
                .expect("bundle always has an icon")
                .clone(),
        )
        .tooltip("sayit — warming up")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(move |app, event| {
            let id = event.id().as_ref();
            if id == "quit" {
                app.exit(0); // RunEvent::Exit kills the sidecar on the way out
            } else if id == "update" {
                update::install(app);
            } else if id == "about" {
                // explorer.exe opens URLs in the default browser — no
                // opener plugin needed for one link.
                let _ = std::process::Command::new("explorer")
                    .arg("https://github.com/KhalidAdan/sayit")
                    .spawn();
            } else if id == "dictionary" {
                crate::dictionary::show(app);
            } else if id == "completionvoice" {
                let requested = completion_voice.is_checked().unwrap_or(false);
                let effective = crate::sounds::set_completion_voice(app, requested);
                let _ = completion_voice.set_checked(effective);
            } else if id == "keepawake" {
                // The item toggles itself; report the new state upward, let
                // the coordinator manage its timer, and persist the choice.
                // update() mutates one field under the settings lock, so the
                // untouched fields (the dictionary!) survive the write even
                // against a concurrent autosave.
                let on = keep_awake.is_checked().unwrap_or(false);
                println!("[sayit] keep engine awake: {on}");
                let _ = app.emit("keep_awake", on);
                settings::update(app, |saved| saved.keep_awake = on);
            } else if id == "autostart" {
                let launcher = app.autolaunch();
                let flip = match launcher.is_enabled() {
                    Ok(true) => launcher.disable(),
                    _ => launcher.enable(),
                };
                if let Err(e) = flip {
                    eprintln!("[sayit] autostart toggle failed: {e}");
                }
                let _ = autostart.set_checked(launcher.is_enabled().unwrap_or(false));
            } else if let Some(name) = id.strip_prefix("mic:") {
                let choice = (!name.is_empty()).then(|| name.to_string());
                println!(
                    "[sayit] microphone: {}",
                    choice.as_deref().unwrap_or("system default")
                );
                *app.state::<MicChoice>().0.lock().unwrap() = choice.clone();
                for item in &mic_items {
                    let _ = item.set_checked(item.id().as_ref() == id);
                }
                settings::update(app, |saved| saved.microphone = choice);
            } else if let Some(key) = id.strip_prefix("key:") {
                // Claim first, save only on success: a key another app owns
                // must never become the saved choice. The status line says
                // what happened until the next take redraws it.
                let status = match trigger::claim(app, key) {
                    Ok(()) => {
                        settings::update(app, |saved| saved.trigger_key = key.to_string());
                        format!("trigger key: {key} — hold it to dictate")
                    }
                    Err(why) => {
                        eprintln!("[sayit] trigger: {why}");
                        match trigger::claimed() {
                            Some(old) => format!("{why} — still on {old}"),
                            None => format!("{why} — try another key"),
                        }
                    }
                };
                app.state::<Arc<WindowsBackend>>().set_tray_status(&status);
                // Clicking a check item toggles it; redraw all twelve from
                // the truth so exactly the chosen key stays checked.
                let chosen = trigger::chosen();
                for item in &key_items {
                    let mine = item.id().as_ref().strip_prefix("key:");
                    let _ = item.set_checked(mine.is_some() && mine == chosen.as_deref());
                }
            }
        })
        .build(app)?;

    backend.tray.lock().unwrap().replace(Handles {
        icon: tray,
        status,
        menu,
    });
    Ok(())
}
