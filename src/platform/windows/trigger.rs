//! The Windows trigger: one F key, held to dictate. Which key is a choice
//! (settings.json `trigger_key`, switched live from the tray), so the claim
//! happens at runtime: "another app already owns this key" costs a status
//! line, never a sayit that can't launch.
//!
//! "Claim" is Windows' RegisterHotKey underneath: one owner per key,
//! first come first served, and the key stops reaching every other app
//! while we hold it.

use crate::coordinator::Event;
use crate::settings::Settings;
use crate::App;
use rune::{Shortcut, ShortcutError, ShortcutId, ShortcutPhase};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

/// The keys the tray offers. Bare F keys: every keyboard has them, and
/// there's no chord to keep held while talking.
pub(super) const KEYS: [&str; 12] = [
    "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12",
];

/// The original key, kept as the default: almost nothing else uses F9.
const DEFAULT: &str = "F9";

/// Windows fires auto-repeat Pressed events while the key is held; only the
/// first may start a take.
static HELD: AtomicBool = AtomicBool::new(false);

/// Where the trigger stands. The tray's checkmark and the status-line hint
/// both read it.
enum Trigger {
    /// Before boot's claim; only visible in a startup race.
    Unclaimed,
    /// This key is ours; holding it dictates.
    Claimed(String),
    /// The chosen key belonged to another app at boot, so nothing is claimed.
    Busy(String),
}

static TRIGGER: Mutex<Trigger> = Mutex::new(Trigger::Unclaimed);

/// What to hand back to Windows when the key changes.
static REGISTERED: Mutex<Option<ShortcutId>> = Mutex::new(None);

fn on_key(app: &App, phase: ShortcutPhase) {
    match phase {
        ShortcutPhase::Pressed => {
            if !HELD.swap(true, Ordering::SeqCst) {
                app.tell(Event::Pressed);
            }
        }
        ShortcutPhase::Released => finish_take(app),
    }
}

fn finish_take(app: &App) {
    if HELD.swap(false, Ordering::SeqCst) {
        app.tell(Event::Released {
            key_up_ms: crate::hotkey::now_ms(),
        });
    }
}

/// A settings value as one of our keys, or None. Forgiving about case and
/// stray spaces, since people edit settings.json by hand.
fn normalize(raw: &str) -> Option<String> {
    let key = raw.trim().to_ascii_uppercase();
    KEYS.contains(&key.as_str()).then_some(key)
}

/// The saved key, falling back to F9 (with a log line, not an error) when
/// the file holds something we don't offer.
pub(super) fn saved_key(saved: &Settings) -> String {
    normalize(&saved.trigger_key).unwrap_or_else(|| {
        eprintln!(
            "[sayit] trigger_key {:?} isn't F1–F12 — using {DEFAULT}",
            saved.trigger_key
        );
        DEFAULT.to_string()
    })
}

/// The key actually claimed right now, if any.
pub(super) fn claimed() -> Option<String> {
    match &*TRIGGER.lock().unwrap() {
        Trigger::Claimed(key) => Some(key.clone()),
        _ => None,
    }
}

/// The key the user chose, claimed or not. The tray checks this one.
pub(super) fn chosen() -> Option<String> {
    match &*TRIGGER.lock().unwrap() {
        Trigger::Claimed(key) | Trigger::Busy(key) => Some(key.clone()),
        Trigger::Unclaimed => None,
    }
}

pub(super) fn hint() -> String {
    hint_for(&TRIGGER.lock().unwrap())
}

fn hint_for(trigger: &Trigger) -> String {
    match trigger {
        Trigger::Unclaimed => "no trigger key yet".into(),
        Trigger::Claimed(key) => format!("hold {key} to dictate"),
        Trigger::Busy(key) => format!("{key} is busy in another app; pick another key in the tray"),
    }
}

/// Boot: claim the saved key. A failure is recorded for the hint, not
/// raised; sayit still starts, and the tray can pick another key.
pub(super) fn claim_saved(app: &App) {
    let key = saved_key(&crate::settings::load());
    if let Err(why) = claim(app, &key) {
        eprintln!("[sayit] trigger: {why}");
        let mut trigger = TRIGGER.lock().unwrap();
        *trigger = Trigger::Busy(key);
        app.tell(Event::TriggerChanged(hint_for(&trigger)));
    }
}

/// Make `key` the trigger. The new key is claimed before the old one is
/// released, so a failure leaves whatever worked still working. Waits for
/// the event loop, which owns the keys: never call it from there.
pub(super) fn claim(app: &App, key: &str) -> Result<(), String> {
    let mut trigger = TRIGGER.lock().unwrap();
    if matches!(&*trigger, Trigger::Claimed(current) if current == key) {
        return Ok(());
    }
    let shortcut: Shortcut = key.parse().map_err(|e| describe(key, &e))?;
    let keys = &app.dictionary_window;
    let registered = keys
        .register_hold_shortcut(shortcut, {
            let app = app.clone();
            move |_, event, _| on_key(&app, event.phase)
        })
        .map_err(|e| describe(key, &e))?;
    let previous = REGISTERED.lock().unwrap().replace(registered);
    if let (Trigger::Claimed(old), Some(id)) = (&*trigger, previous) {
        // Once the old key is released from us, its key-up can't reach us
        // either. Finish a take it started, or HELD would stay stuck and
        // the new key could never start one.
        finish_take(app);
        if let Err(e) = keys.unregister_shortcut(id) {
            eprintln!("[sayit] couldn't release {old}: {e}");
        }
    }
    *trigger = Trigger::Claimed(key.to_string());
    println!("[sayit] trigger key claimed: {key}");
    app.tell(Event::TriggerChanged(hint_for(&trigger)));
    Ok(())
}

/// A conflict (Windows' ERROR_HOTKEY_ALREADY_REGISTERED) is the one failure
/// a person can act on, so it gets plain words.
fn describe(key: &str, error: &ShortcutError) -> String {
    match error {
        ShortcutError::Conflict => format!("{key} is busy in another app"),
        other => format!("couldn't claim {key}: {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offered_keys_pass_through() {
        for key in KEYS {
            assert_eq!(normalize(key).as_deref(), Some(key));
        }
    }

    #[test]
    fn hand_edits_are_forgiven() {
        assert_eq!(normalize(" f7 ").as_deref(), Some("F7"));
    }

    #[test]
    fn keys_we_dont_offer_are_refused() {
        for raw in ["F13", "F0", "", "Ctrl+F9", "banana"] {
            assert_eq!(normalize(raw), None, "{raw:?}");
        }
    }

    #[test]
    fn a_bad_saved_key_falls_back_to_f9() {
        let saved = Settings {
            trigger_key: "F13".into(),
            ..Settings::default()
        };
        assert_eq!(saved_key(&saved), "F9");
    }

    #[test]
    fn hints_name_the_key() {
        assert_eq!(
            hint_for(&Trigger::Claimed("F7".into())),
            "hold F7 to dictate"
        );
        assert!(hint_for(&Trigger::Busy("F7".into())).starts_with("F7 is busy"));
    }

    #[test]
    fn every_offered_key_is_one_rune_can_claim() {
        for key in KEYS {
            assert!(key.parse::<Shortcut>().is_ok(), "{key}");
        }
    }

    #[test]
    fn a_taken_key_gets_plain_words() {
        assert_eq!(
            describe("F7", &ShortcutError::Conflict),
            "F7 is busy in another app"
        );
    }
}
