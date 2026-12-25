//! The setup window: first run on a new machine, and Diagnostics after
//! that. It shows what setup.rs finds, starts the preparation, and lets the
//! user prove typing and sound work before the key disappears into the tray.

// Windows ships its engine beside the exe and never opens this window.
#![allow(dead_code)]

use crate::platform::Platform;
use crate::setup::{Check, Progress, Snapshot};
use crate::ui::look::{self, BACKGROUND};
use crate::App;
use rune::{
    col, el, icon, rich, row, text, text_input, AppSpec, Color, Cursor, Curve, Cx, Easing, El,
    Family, Icon, Key, KeyEvent, LiveRegion, Modifier, ScrollSpec, Span, Spring, TextCase,
    TextEdit, TextStyle, Tx, WindowSpec,
};

const GOLD: u32 = 0xe8b04a;
const RED: u32 = 0xf87171;
const INK: u32 = 0xf4f4f5;
const ZINC_300: u32 = 0xd4d4d8;
const ZINC_400: u32 = 0xa1a1aa;
const ZINC_500: u32 = 0x71717a;
const ZINC_700: u32 = 0x3f3f46;
const ZINC_800: u32 = 0x27272a;

/// How far the sections below the circuit are indented: past its line.
const INDENT: f32 = 28.0;
const PASTE_TARGET: &str = "paste-target";

pub struct Setup {
    app: App,
    /// None until the first probes come back.
    snapshot: Option<Snapshot>,
    /// The "Prepare" button was pressed and hasn't answered yet.
    preparing: bool,
    progress: Option<Progress>,
    error: Option<String>,
    paste_target: TextEdit,
    caps: [Keycap; 2],
}

/// One of the two drawn Ctrl keys: they light up as you tap the real one.
#[derive(Default)]
struct Keycap {
    down: bool,
    release_at: Option<f64>,
}

// ---- the window -------------------------------------------------------

pub fn window() -> rune::App<Setup> {
    look::window(AppSpec {
        min_size: Some((500.0, 560.0)),
        families: (
            r#""Adwaita Sans", "Segoe UI Variable", system-ui"#,
            r#""Adwaita Mono", ui-monospace"#,
        ),
        poll: Some(Setup::poll),
        ..AppSpec::without_init("sayit — this machine", (560.0, 680.0), view)
    })
    .modifier_keys()
    .on_key_capture(Setup::on_key)
    .on_key_up_capture(Setup::on_key)
}

/// Add the window, still hidden, to the app that runs the event loop.
pub fn attach<S: 'static>(host: &mut rune::App<S>, window: rune::App<Setup>, app: &App) {
    let app = app.clone();
    host.window(WindowSpec::from_app(
        "setup",
        window.init(move || Setup::new(app)),
    ));
}

pub fn open(app: &App) {
    app.setup_window.open();
}

pub fn close(app: &App) {
    app.setup_window.close();
}

/// A download moved on.
pub fn progress(app: &App, progress: Progress) {
    app.setup_window.update(move |setup, tx| {
        setup.progress = Some(progress);
        tx.animated();
    });
}

/// Probe the machine again and show what comes back.
pub fn refresh(app: &App) {
    let app = app.clone();
    crate::spawn(async move {
        let probe = app.clone();
        if let Ok(snapshot) = crate::blocking(move || Ok(crate::setup::snapshot(&probe))).await {
            app.setup_window
                .update(move |setup, _| setup.show(snapshot));
        }
    });
}

impl Setup {
    fn new(app: App) -> Self {
        refresh(&app);
        Self {
            app,
            snapshot: None,
            preparing: false,
            progress: None,
            error: None,
            paste_target: TextEdit::new(""),
            caps: Default::default(),
        }
    }

    fn show(&mut self, snapshot: Snapshot) {
        self.preparing = false;
        self.error = snapshot.error.clone();
        self.snapshot = Some(snapshot);
    }

    // ---- what the controls do -----------------------------------------

    fn prepare(&mut self) {
        self.preparing = true;
        self.error = None;
        let app = self.app.clone();
        crate::spawn(async move {
            // A failure is also in the snapshot the refresh brings back.
            let _ = app.platform.setup_begin(app.clone()).await;
            refresh(&app);
        });
    }

    fn finish(&mut self) {
        let app = self.app.clone();
        crate::spawn(async move {
            let commit = app.clone();
            let done = crate::blocking(move || commit.platform.setup_finish(&commit)).await;
            app.setup_window
                .update(move |setup, _| setup.error = done.err());
        });
    }

    /// The field takes focus with the next frame; the paste arrives after
    /// the clipboard has settled, well past that.
    fn test_paste(&mut self, tx: &mut Tx) {
        self.paste_target.clear();
        tx.focus(PASTE_TARGET, true);
        let app = self.app.clone();
        crate::spawn(async move {
            let paste = app.clone();
            if let Err(e) = crate::blocking(move || paste.platform.setup_test_injection()).await {
                app.setup_window
                    .update(move |setup, _| setup.error = Some(e));
            }
        });
    }

    // ---- the keycaps --------------------------------------------------

    /// The keycaps are explanatory, not another global listener: this reads
    /// left Control and nothing else.
    fn on_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        match event.key {
            Key::Modifier {
                modifier: Modifier::ControlLeft,
                pressed: true,
            } => {
                if let Some(cap) = self.caps.iter_mut().find(|cap| !cap.down) {
                    *cap = Keycap {
                        down: true,
                        release_at: None,
                    };
                }
            }
            Key::Modifier {
                modifier: Modifier::ControlLeft | Modifier::ControlRight,
                pressed: false,
            } => {
                for cap in self.caps.iter_mut().filter(|cap| cap.down) {
                    cap.release_at.get_or_insert(tx.clock() + 0.12);
                }
            }
            _ => {}
        }
        false
    }

    fn poll(&mut self, now: f64, tx: &mut Tx) -> bool {
        let mut changed = false;
        for cap in &mut self.caps {
            match cap.release_at {
                Some(at) if at <= now => {
                    *cap = Keycap::default();
                    changed = true;
                    tx.animated();
                }
                Some(at) => tx.wake_at(at),
                None => {}
            }
        }
        changed
    }
}

// ---- the view ---------------------------------------------------------

fn view(setup: &Setup, cx: &mut Cx<Setup>) -> El {
    let narrow = cx.window_width() <= 520.0;
    let main = col()
        .key("main")
        .w_full()
        .max_w(560.0)
        .pt(30.0)
        .pb(28.0)
        .px(if narrow { 22.0 } else { 34.0 })
        .child(header(setup, narrow))
        .child(circuit(setup))
        .child(proof(setup))
        .child(privacy())
        .children(setup.error.as_deref().map(error))
        .child(footer(setup));
    col()
        .key("setup")
        .w_full()
        .h_full()
        .fill(Color::srgb(BACKGROUND))
        .instant_changes()
        .motion(Spring::NONE)
        .scroll(ScrollSpec::default())
        .items_center()
        .child(main)
}

fn header(setup: &Setup, narrow: bool) -> El {
    let first_run = setup
        .snapshot
        .as_ref()
        .is_none_or(|snapshot| snapshot.first_run);
    let title = if first_run {
        "Teach sayit this machine."
    } else {
        "This machine, inspected."
    };
    let gesture = row()
        .key("gesture")
        .gap(7.0)
        .items_center()
        .child(keycap("key-one", &setup.caps[0]))
        .child(el().size(8.0, 1.0).fill(Color::srgb(ZINC_700)))
        .child(keycap("key-two", &setup.caps[1]));
    let words = col()
        .key("header")
        .w_full()
        .child(
            text("The key that listens")
                .text_case(TextCase::Uppercase)
                .font(mono(11.0, 600.0, 11.0).tracking(1.32))
                .color(Color::srgb(GOLD))
                .mb(8.0),
        )
        .child(
            text(title)
                .role("heading")
                .font(TextStyle::new(28.0, 400.0).lh(30.24).tracking(-0.98))
                .color(Color::srgb(INK))
                .wrap(),
        )
        .child(
            text(
                "Two taps start listening. One tap finishes the thought. Before the key \
                 disappears, check the circuit once.",
            )
            .font(TextStyle::new(14.0, 400.0).lh(21.0))
            .color(Color::srgb(ZINC_400))
            .wrap()
            .mt(11.0),
        );
    if narrow {
        words
            .pt(64.0)
            .child(gesture.pin(Some(0.0), Some(2.0), None, None))
    } else {
        words
            .pr(150.0)
            .child(gesture.pin(None, Some(2.0), Some(0.0), None))
    }
}

fn keycap(key: &'static str, cap: &Keycap) -> El {
    // A pressed key sinks by exactly the thickness of its front edge.
    let (edge, line, ink) = if cap.down {
        (1.0, GOLD, 0xf6ca77)
    } else {
        (4.0, ZINC_700, ZINC_300)
    };
    let quick = Curve::tween(0.1, Easing::EASE);
    el().key(key)
        .size(56.0, 46.0)
        .radius(8.0)
        .fill(Color::srgb(0x18181b))
        .border_sides([1.0, 1.0, edge, 1.0], Color::srgb(line))
        .border_layout()
        .center()
        .offset(0.0, if cap.down { 3.0 } else { 0.0 })
        .animated_changes()
        .offset_motion(quick)
        .motion(Spring::new(0.1, 0.0))
        .child(
            text("Ctrl")
                .font(mono(11.0, 600.0, 11.0))
                .color(Color::srgb(ink)),
        )
}

// ---- the four checks --------------------------------------------------

/// A check's light: not looked at yet, fine, or in the way.
#[derive(Clone, Copy)]
enum Light {
    Unknown,
    Ok,
    Fail,
}

impl Light {
    fn of(ok: bool) -> Self {
        if ok {
            Self::Ok
        } else {
            Self::Fail
        }
    }

    fn word(self) -> &'static str {
        match self {
            Self::Unknown => "Checking",
            Self::Ok => "Ready",
            Self::Fail => "Needed",
        }
    }
}

fn circuit(setup: &Setup) -> El {
    let found = setup.snapshot.as_ref();
    let probe = |check: fn(&Snapshot) -> &Check, looking: &'static str| match found.map(check) {
        Some(check) => (Light::of(check.ok), check.detail.clone()),
        None => (Light::Unknown, looking.to_string()),
    };
    let (keyboard, keyboard_detail) = probe(|s| &s.keyboard, "Looking for a keyboard…");
    let (typing, typing_detail) = probe(|s| &s.typing, "Checking the virtual key…");
    let (microphone, microphone_detail) = probe(|s| &s.microphone, "Looking for an input…");
    let (engine, engine_detail) = match found {
        None => (
            Light::Unknown,
            "Whisper small · stays on this machine".to_string(),
        ),
        Some(s) if s.assets_ok => (Light::Ok, format!("Whisper small · {}", s.model_path)),
        Some(s) => (
            Light::of(s.ready),
            "Whisper small · downloads once, then stays here".to_string(),
        ),
    };
    // The page always said "Needed" here, even before it had looked.
    let engine_word = if matches!(engine, Light::Ok) {
        "Ready"
    } else {
        "Needed"
    };
    col()
        .key("circuit")
        .label("Machine readiness")
        .w_full()
        .mt(27.0)
        .child(
            el().key("wire")
                .pin(Some(7.0), Some(23.0), None, Some(23.0))
                .w(1.0)
                .fill(Color::srgb(ZINC_800)),
        )
        .child(check(
            "Control trigger",
            keyboard,
            keyboard.word(),
            keyboard_detail,
            None,
        ))
        .child(check("Typing", typing, typing.word(), typing_detail, None))
        .child(check(
            "Microphone",
            microphone,
            microphone.word(),
            microphone_detail,
            None,
        ))
        .child(check(
            "Local engine",
            engine,
            engine_word,
            engine_detail,
            setup.progress.as_ref().map(download),
        ))
}

fn check(
    title: &'static str,
    light: Light,
    word: &'static str,
    detail: String,
    below: Option<El>,
) -> El {
    let (dot, ring, ink) = match light {
        Light::Unknown => (0x52525b, ZINC_700, ZINC_500),
        Light::Ok => (GOLD, GOLD, GOLD),
        Light::Fail => (RED, RED, RED),
    };
    // A dot, a gap in the background's colour (it interrupts the wire), and
    // a ring just outside.
    let node = el()
        .size(15.0, 15.0)
        .mt(3.0)
        .mr(1.0)
        .radius(7.5)
        .fill(Color::srgb(BACKGROUND))
        .box_shadow(rune::Shadow {
            spread: 1.0,
            color: Color::srgb(ring),
            ..Default::default()
        })
        .center()
        .child(el().size(7.0, 7.0).radius(3.5).fill(Color::srgb(dot)));
    let words = row()
        .w_full()
        .gap(12.0)
        .items_start()
        .child(node)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .child(heading(title))
                .child(small(detail).wrap().mt(3.0))
                .children(below),
        )
        .child(
            text(word)
                .text_case(TextCase::Uppercase)
                .font(mono(10.0, 500.0, 15.0))
                .color(Color::srgb(ink))
                .mt(1.0),
        );
    col().key(title).w_full().min_h(61.0).child(words)
}

/// "engine · downloading · 12.3 MB / 480 MB", under a bar.
fn download(progress: &Progress) -> El {
    let done = progress.downloaded as f32 / progress.total.max(1) as f32;
    let label = format!(
        "{} · {} · {} / {}",
        progress.asset,
        progress.phase,
        megabytes(progress.downloaded),
        megabytes(progress.total)
    );
    col()
        .key("download")
        .w_full()
        .child(
            row()
                .w_full()
                .h(3.0)
                .mt(8.0)
                .radius(1.5)
                .clip_rounded(1.5)
                .fill(Color::srgb(ZINC_800))
                .child(
                    el().key("done")
                        .h_full()
                        .w_frac(done.min(1.0))
                        .fill(Color::srgb(GOLD))
                        .animated_changes()
                        .frame_motion(Curve::tween(0.18, Easing::LINEAR)),
                ),
        )
        .child(
            text(label)
                .key("progress-copy")
                .font(mono(11.0, 400.0, 14.85))
                .color(Color::srgb(ZINC_500))
                .live_region(LiveRegion::Polite)
                .wrap()
                .mt(3.0),
        )
}

fn megabytes(bytes: u64) -> String {
    let megabytes = bytes as f64 / 1024.0 / 1024.0;
    if megabytes > 100.0 {
        format!("{megabytes:.0} MB")
    } else {
        format!("{megabytes:.1} MB")
    }
}

// ---- the proof, the promise, the way out ------------------------------

fn proof(setup: &Setup) -> El {
    let focused = setup.paste_target.focused;
    let target = text_input(&setup.paste_target, TextStyle::new(12.0, 400.0).lh(18.0))
        .key(PASTE_TARGET)
        .label("Injection test result")
        .placeholder("Test text lands here", Color::srgb(ZINC_500))
        .color(Color::srgb(INK))
        .grow(1.0)
        .min_w(0.0)
        .h(34.0)
        .px(10.0)
        .py(8.0)
        .radius(7.0)
        .fill(Color::srgb(BACKGROUND))
        .border(1.0, Color::srgb(if focused { GOLD } else { ZINC_700 }))
        .focus_within_ring(2.0, 0.0, Color::srgb(GOLD).alpha(0.15))
        .on_edit(|setup: &mut Setup| &mut setup.paste_target);
    col()
        .key("proof")
        .mt(4.0)
        .ml(INDENT)
        .padding(14.0)
        .radius(10.0)
        .fill(Color::srgb(0x111113))
        .border(1.0, Color::srgb(ZINC_800))
        .border_layout()
        .child(heading("Prove the last inch"))
        .child(
            small("Focus stays here while sayit sends a contained test paste.")
                .wrap()
                .mt(3.0),
        )
        .child(
            row()
                .mt(10.0)
                .gap(7.0)
                .child(target)
                .child(
                    quiet("test-paste", "Test typing")
                        .on_press(|setup: &mut Setup, tx: &mut Tx| setup.test_paste(tx)),
                )
                .child(
                    button("test-sound", "♪", ZINC_400)
                        .label("Test recording sound")
                        .w(34.0)
                        .px(0.0)
                        .border(1.0, Color::srgb(ZINC_700))
                        .on_press(|setup: &mut Setup| crate::play_sound(&setup.app, "press")),
                ),
        )
}

static SHIELD: Icon = Icon {
    name: "shield",
    view: 16.0,
    body: r#"<path fill="currentColor" d="M8 1.25 2.5 3.3v3.9c0 3.3 2.3 6.2 5.5 7.55 3.2-1.35 5.5-4.25 5.5-7.55V3.3L8 1.25Zm0 1.6 4 1.5V7.2c0 2.45-1.6 4.7-4 5.85-2.4-1.15-4-3.4-4-5.85V4.35l4-1.5Z"/>"#,
};

fn privacy() -> El {
    const PROMISE: &str = "Nothing typed is read.";
    let words = format!(
        "{PROMISE} sayit inspects events only long enough to identify clean left-Control or \
         remapped-Caps taps. Every other event is discarded immediately and no keys are logged."
    );
    let mut promise = Span::new(0, PROMISE.len());
    promise.weight = Some(700.0);
    promise.color = Some(Color::srgb(ZINC_400));
    row()
        .key("privacy")
        .mt(17.0)
        .ml(INDENT)
        .gap(9.0)
        .items_start()
        .child(icon(&SHIELD, 16.0).color(Color::srgb(ZINC_500)))
        .child(
            rich(words, vec![promise])
                .font(TextStyle::new(11.0, 400.0).lh(15.95))
                .color(Color::srgb(ZINC_500))
                .grow(1.0)
                .min_w(0.0),
        )
}

fn error(sentence: &str) -> El {
    row()
        .key("error")
        .role("alert")
        .mt(14.0)
        .ml(INDENT)
        .pl(10.0)
        .border_sides([0.0, 0.0, 0.0, 2.0], Color::srgb(RED))
        .border_layout()
        .child(
            text(sentence)
                .font(mono(11.0, 400.0, 15.95))
                .color(Color::srgb(0xfca5a5))
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
        )
}

fn footer(setup: &Setup) -> El {
    let found = setup.snapshot.as_ref();
    let first_run = found.is_none_or(|s| s.first_run);
    let running = setup.preparing || found.is_some_and(|s| s.running);
    let act = if found.is_some_and(|s| s.ready) {
        primary("finish", if first_run { "Start sayit" } else { "Done" })
            .on_press(|setup: &mut Setup| setup.finish())
    } else {
        let label = match found {
            _ if running => "Preparing…",
            Some(s) if s.assets_ok => "Warm the engine",
            _ => "Prepare this machine",
        };
        let blocked = found.is_some_and(|s| !(s.keyboard.ok && s.typing.ok && s.microphone.ok));
        let button = primary("prepare", label);
        if running || blocked {
            button.disabled(true).cursor(Cursor::Wait).opacity(0.5)
        } else {
            button.on_press(|setup: &mut Setup| setup.prepare())
        }
    };
    row()
        .key("footer")
        .mt(20.0)
        .ml(INDENT)
        .gap(8.0)
        .child(act)
        .child(
            quiet("close", if first_run { "Not now" } else { "Close" })
                .on_press(|_: &mut Setup, tx: &mut Tx| tx.close_window()),
        )
}

// ---- the small parts --------------------------------------------------

fn button(key: &'static str, label: &'static str, ink: u32) -> El {
    row()
        .key(key)
        .role("button")
        .label(label)
        .h(34.0)
        .px(12.0)
        .center()
        .radius(7.0)
        .cursor(Cursor::Pointer)
        .focus_ring(2.0, 2.0, Color::srgb(GOLD))
        .child(
            text(label)
                .font(TextStyle::new(12.0, 650.0).lh(18.0))
                .color(Color::srgb(ink)),
        )
}

fn primary(key: &'static str, label: &'static str) -> El {
    button(key, label, 0x18130a)
        .fill(Color::srgb(GOLD))
        .hover_fill(Color::srgb(0xf0bf64))
}

fn quiet(key: &'static str, label: &'static str) -> El {
    button(key, label, ZINC_300)
        .fill(Color::srgb(ZINC_800))
        .hover_fill(Color::srgb(ZINC_700))
}

fn heading(words: &'static str) -> El {
    text(words)
        .role("heading")
        .font(TextStyle::new(13.0, 650.0).lh(19.5))
        .color(Color::srgb(INK))
}

fn small(words: impl Into<String>) -> El {
    text(words.into())
        .font(TextStyle::new(11.0, 400.0).lh(14.85))
        .color(Color::srgb(ZINC_500))
}

fn mono(size: f32, weight: f32, line_height: f32) -> TextStyle {
    TextStyle::new(size, weight)
        .lh(line_height)
        .family(Family::Mono)
}

#[cfg(test)]
mod tests {
    use super::megabytes;

    #[test]
    fn sizes_read_like_the_download_they_describe() {
        assert_eq!(megabytes(0), "0.0 MB");
        assert_eq!(megabytes(13 * 1024 * 1024 / 2), "6.5 MB");
        assert_eq!(megabytes(487 * 1024 * 1024 + 700_000), "488 MB");
    }
}
