//! GNOME/KDE StatusNotifierItem tray implemented directly over D-Bus. This
//! avoids requiring libayatana-appindicator on the immutable host.

use crate::coordinator::Event;
use crate::{autostart, settings, ui, App};
use ksni::blocking::{Handle, TrayMethods};

pub(super) struct SayitTray {
    app: App,
    pub(super) status: String,
    microphone: Option<String>,
    microphones: Vec<Option<String>>,
    keep_awake: bool,
    completion_voice: bool,
    completion_voice_available: bool,
    autostart: bool,
}

impl ksni::Tray for SayitTray {
    const MENU_ON_ACTIVATE: bool = true;

    fn id(&self) -> String {
        "dev.khalid.sayit".into()
    }

    fn title(&self) -> String {
        format!("sayit — {}", self.status)
    }

    fn icon_name(&self) -> String {
        "audio-input-microphone-symbolic".into()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: "sayit".into(),
            description: self.status.clone(),
            ..Default::default()
        }
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::*;

        let selected = self
            .microphones
            .iter()
            .position(|m| m == &self.microphone)
            .unwrap_or(0);
        let mic_options = self
            .microphones
            .iter()
            .map(|mic| RadioItem {
                label: mic.clone().unwrap_or_else(|| "System default".into()),
                ..Default::default()
            })
            .collect();

        vec![
            StandardItem {
                label: self.status.clone(),
                enabled: false,
                ..Default::default()
            }
            .into(),
            ksni::MenuItem::Separator,
            SubMenu {
                label: "Microphone".into(),
                submenu: vec![RadioGroup {
                    selected,
                    options: mic_options,
                    select: Box::new(|this: &mut Self, index| {
                        let choice = this.microphones.get(index).cloned().flatten();
                        this.microphone = choice.clone();
                        *this.app.microphone.lock().unwrap() = choice.clone();
                        settings::update(|saved| saved.microphone = choice);
                    }),
                }
                .into()],
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Dictionary…".into(),
                activate: Box::new(|this: &mut Self| ui::dictionary::open(&this.app)),
                ..Default::default()
            }
            .into(),
            CheckmarkItem {
                label: if self.completion_voice_available {
                    "Completion voice".into()
                } else {
                    "Completion voice (no sound installed)".into()
                },
                enabled: self.completion_voice_available,
                checked: self.completion_voice,
                activate: Box::new(|this: &mut Self| {
                    this.completion_voice =
                        crate::sounds::set_completion_voice(&this.app, !this.completion_voice);
                }),
                ..Default::default()
            }
            .into(),
            CheckmarkItem {
                label: "Keep engine awake".into(),
                checked: self.keep_awake,
                activate: Box::new(|this: &mut Self| {
                    this.keep_awake = !this.keep_awake;
                    this.app.tell(Event::KeepAwake(this.keep_awake));
                    let on = this.keep_awake;
                    settings::update(|saved| saved.keep_awake = on);
                }),
                ..Default::default()
            }
            .into(),
            CheckmarkItem {
                label: "Start at login".into(),
                checked: self.autostart,
                activate: Box::new(|this: &mut Self| this.autostart = autostart::toggle()),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Diagnostics…".into(),
                activate: Box::new(|this: &mut Self| ui::setup::open(&this.app)),
                ..Default::default()
            }
            .into(),
            ksni::MenuItem::Separator,
            StandardItem {
                label: "made by the Dream Team — GitHub ↗".into(),
                activate: Box::new(|_| {
                    let _ = std::process::Command::new("gio")
                        .args(["open", "https://github.com/KhalidAdan/sayit"])
                        .spawn();
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Quit sayit".into(),
                icon_name: "application-exit".into(),
                activate: Box::new(|this: &mut Self| this.app.quit()),
                ..Default::default()
            }
            .into(),
        ]
    }
}

pub(super) fn build(app: &App, saved: &settings::Settings) -> Result<Handle<SayitTray>, String> {
    let mut microphones = vec![None];
    microphones.extend(crate::capture::list_inputs().into_iter().map(Some));
    let tray = SayitTray {
        app: app.clone(),
        status: "warming up…".into(),
        microphone: saved.microphone.clone(),
        microphones,
        keep_awake: saved.keep_awake,
        completion_voice: app.sounds.completion_voice(),
        completion_voice_available: app.sounds.accept_available(),
        autostart: autostart::is_enabled(),
    };
    tray.spawn().map_err(|e| e.to_string())
}
