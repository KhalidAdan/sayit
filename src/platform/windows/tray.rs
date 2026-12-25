//! The tray: sayit's only permanent visible presence. Status, microphone,
//! trigger key, completion voice, engine policy, autostart, and Quit live
//! here as the key's physical switches rather than a separate settings
//! screen.
//!
//! The status text comes from the coordinator (which owns the state
//! machine): it decides, this renders. The menu is drawn whole from the
//! truth after every change, so no item can drift from what it stands for.

use super::{trigger, update};
use crate::coordinator::Event;
use crate::platform::Platform;
use crate::update::Update;
use crate::{autostart, settings, ui, App};
use rune::{TrayEvent, TrayIcon, TrayItem, TraySpec};

const ICON: &[u8] = include_bytes!("../../../icons/32x32.png");
const ABOUT_URL: &str = "https://github.com/KhalidAdan/sayit";

pub(super) struct Tray {
    app: App,
    native: rune::Tray,
    status: String,
    /// The input devices present at boot. (A saved mic that's currently
    /// unplugged shows nothing checked but stays saved — capture falls back
    /// to default until it returns.)
    microphones: Vec<String>,
    /// The key the user chose. Set from settings before boot claims it, so
    /// the check reflects the choice; whether the claim worked is the
    /// status line's job.
    trigger_key: String,
    keep_awake: bool,
    autostart: bool,
    /// Downloaded, verified, and waiting to be picked.
    update: Option<Update>,
}

pub(super) fn build(app: &App, saved: &settings::Settings) -> Result<Tray, String> {
    let icon = TrayIcon::from_png(ICON).map_err(|e| e.to_string())?;
    let spec = TraySpec::new("sayit", "sayit", icon)
        .tooltip("sayit — warming up")
        .menu_on_primary_click(true);
    let native = rune::Tray::new(spec, {
        let app = app.clone();
        move |event| {
            if let TrayEvent::Menu(id) = event {
                chosen(&app, &id);
            }
        }
    })
    .map_err(|e| e.to_string())?;
    let tray = Tray {
        app: app.clone(),
        native,
        status: "warming up…".into(),
        microphones: crate::capture::list_inputs(),
        trigger_key: trigger::saved_key(saved),
        keep_awake: saved.keep_awake,
        autostart: autostart::is_enabled(),
        update: None,
    };
    tray.draw();
    Ok(tray)
}

impl Tray {
    pub(super) fn set_status(&mut self, text: &str) {
        self.status = text.to_string();
        self.native.set_tooltip(format!("sayit — {text}"));
        self.draw();
    }

    fn draw(&self) {
        let app = &self.app;
        let microphone = app.microphone.lock().unwrap().clone();
        let mut microphones = vec![TrayItem::check(
            "mic:",
            "System default",
            microphone.is_none(),
        )];
        microphones.extend(self.microphones.iter().map(|name| {
            TrayItem::check(
                format!("mic:{name}"),
                name,
                microphone.as_ref() == Some(name),
            )
        }));
        let keys = trigger::KEYS
            .map(|key| TrayItem::check(format!("key:{key}"), key, key == self.trigger_key));
        let voice_available = app.sounds.accept_available();
        let mut menu = vec![TrayItem::Action {
            id: "status".into(),
            label: self.status.clone(),
            enabled: false,
        }];
        menu.extend(self.update.as_ref().map(|update| {
            TrayItem::action(
                "update",
                format!("Update to v{} — restarts sayit", update.version),
            )
        }));
        menu.extend([
            TrayItem::Separator,
            TrayItem::submenu("Microphone", microphones),
            TrayItem::submenu("Trigger key", keys),
            // The dictionary: the one piece of sayit that needs a real
            // window — rows of text want a text editor, not a menu.
            TrayItem::action("dictionary", "Dictionary…"),
            TrayItem::Check {
                id: "completionvoice".into(),
                label: if voice_available {
                    "Completion voice".into()
                } else {
                    "Completion voice (no sound installed)".into()
                },
                enabled: voice_available,
                checked: app.sounds.completion_voice(),
            },
            // Engine override: auto-sleep is the default metabolism; this
            // pins the engine awake for heavy dictation days.
            TrayItem::check("keepawake", "Keep engine awake", self.keep_awake),
            TrayItem::check("autostart", "Start with Windows", self.autostart),
            TrayItem::Separator,
            TrayItem::action("about", "made by the Dream Team — GitHub ↗"),
            TrayItem::action("quit", "Quit sayit"),
        ]);
        self.native.set_menu(menu);
    }
}

/// Change something the menu shows, then redraw the menu.
fn change(app: &App, change: impl FnOnce(&mut Tray)) {
    if let Some(tray) = app.platform.tray.lock().unwrap().as_mut() {
        change(tray);
        tray.draw();
    }
}

/// A menu item was clicked. Runs on the tray's own thread.
fn chosen(app: &App, id: &str) {
    match id {
        "quit" => app.quit(),
        "about" => {
            // explorer.exe opens URLs in the default browser.
            let _ = std::process::Command::new("explorer")
                .arg(ABOUT_URL)
                .spawn();
        }
        "update" => install_update(app),
        "dictionary" => ui::dictionary::open(app),
        "completionvoice" => {
            crate::sounds::set_completion_voice(app, !app.sounds.completion_voice());
            change(app, |_| {});
        }
        "keepawake" => change(app, |tray| {
            tray.keep_awake = !tray.keep_awake;
            let on = tray.keep_awake;
            println!("[sayit] keep engine awake: {on}");
            app.tell(Event::KeepAwake(on));
            settings::update(|saved| saved.keep_awake = on);
        }),
        "autostart" => change(app, |tray| tray.autostart = autostart::toggle()),
        _ => {
            if let Some(name) = id.strip_prefix("mic:") {
                pick_microphone(app, name);
            } else if let Some(key) = id.strip_prefix("key:") {
                pick_trigger_key(app, key);
            }
        }
    }
}

/// A newer sayit is ready. It waits in the menu until someone picks it.
pub(super) fn offer(app: &App, update: Update) {
    change(app, |tray| tray.update = Some(update));
}

fn install_update(app: &App) {
    let started = match app.platform.tray.lock().unwrap().as_ref() {
        Some(Tray {
            update: Some(update),
            ..
        }) => update::install(update),
        _ => return,
    };
    match started {
        Ok(()) => app.quit(),
        Err(e) => {
            eprintln!("[update] install failed: {e}");
            app.platform
                .set_tray_status("the update didn't start — pick it again");
        }
    }
}

/// `name` is empty for the system default.
fn pick_microphone(app: &App, name: &str) {
    let choice = (!name.is_empty()).then(|| name.to_string());
    println!(
        "[sayit] microphone: {}",
        choice.as_deref().unwrap_or("system default")
    );
    *app.microphone.lock().unwrap() = choice.clone();
    change(app, |_| {});
    settings::update(|saved| saved.microphone = choice);
}

/// Claim first, save only on success: a key another app owns must never
/// become the saved choice. The status line says what happened until the
/// next take redraws it.
fn pick_trigger_key(app: &App, key: &str) {
    let status = match trigger::claim(app, key) {
        Ok(()) => {
            settings::update(|saved| saved.trigger_key = key.to_string());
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
    if let Some(key) = trigger::chosen() {
        change(app, |tray| tray.trigger_key = key);
    }
    app.platform.set_tray_status(&status);
}
