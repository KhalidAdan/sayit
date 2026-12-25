//! The dictionary editor. Rows of misheard → corrected pairs, autosaved as
//! you type (no Save button to forget), with a live "try it" preview that
//! runs the real `dictionary::apply` — one algorithm, nothing to drift.
//!
//! The rows here are the window's working model: they may be half finished
//! (empty fields), and those render but are never saved.

use crate::dictionary::{self, Replacement};
use crate::ui::look::{self, BACKGROUND};
use crate::App;
use rune::{
    col, el, icon, row, text, text_input, AppSpec, Color, Curve, Cx, Easing, El, Icon, Key,
    KeyEvent, LiveRegion, ScrollSpec, Spring, TextEdit, TextStyle, Tx,
};

// Seconds. An edit saves itself this long after the last keystroke, and
// "Saved" stays up this long after that.
const SAVE_AFTER: f64 = 0.3;
const SAVED_FOR: f64 = 1.5;
const PREVIEW_AFTER: f64 = 0.12;

const ZINC_100: u32 = 0xf4f4f5;
const ZINC_300: u32 = 0xd4d4d8;
const ZINC_400: u32 = 0x9f9fa9;
const ZINC_500: u32 = 0x71717b;
const ZINC_600: u32 = 0x52525c;
const BLUE_500: u32 = 0x2b7fff;

// The system font (Segoe UI Variable on Windows 11), no webfont: the window
// must render instantly and offline.
const SMALL: TextStyle = TextStyle::new(14.0, 400.0).lh(20.0);
const TINY: TextStyle = TextStyle::new(12.0, 400.0).lh(16.0);

pub struct Dictionary {
    app: App,
    rows: Vec<Row>,
    next_id: u64,
    try_it: TextEdit,
    preview: Option<String>,
    // When each of these falls due, on the window's clock.
    save_at: Option<f64>,
    preview_at: Option<f64>,
    unsay_saved_at: Option<f64>,
}

struct Row {
    /// Names the row's elements, so a field keeps its caret while the rows
    /// around it come and go.
    id: u64,
    from: TextEdit,
    to: TextEdit,
}

// ---- the window -------------------------------------------------------

pub fn window() -> rune::App<Dictionary> {
    look::window(AppSpec {
        min_size: Some((400.0, 420.0)),
        families: ("system-ui", "ui-monospace"),
        poll: Some(Dictionary::poll),
        ..AppSpec::without_init("sayit — dictionary", (440.0, 600.0), view)
    })
    .on_key_capture(|_, event: &KeyEvent, tx| {
        let escape = event.key == Key::Escape;
        if escape {
            tx.close_window();
        }
        escape
    })
    .on_close(|dictionary, _| dictionary.flush())
}

/// Run sayit's event loop until it quits.
pub fn run(host: rune::App<Dictionary>, app: &App) {
    let app = app.clone();
    host.init(move || Dictionary::new(app)).run();
}

/// The tray's "Dictionary…". Reloads first, so the editor can never present
/// — and then autosave — a list staler than the disk's.
pub fn open(app: &App) {
    app.dictionary_window.update(|dictionary, _| {
        dictionary.flush();
        dictionary.load();
    });
    app.dictionary_window.open();
}

impl Dictionary {
    fn new(app: App) -> Self {
        let mut dictionary = Self {
            app,
            rows: Vec::new(),
            next_id: 0,
            try_it: TextEdit::new(""),
            preview: None,
            save_at: None,
            preview_at: None,
            unsay_saved_at: None,
        };
        dictionary.load();
        dictionary
    }

    fn load(&mut self) {
        let saved = self.app.rules.0.lock().unwrap().clone();
        self.rows.clear();
        for rule in &saved {
            self.push(&rule.from, &rule.to);
        }
        self.keep_one_row();
        self.show_preview();
    }

    fn push(&mut self, from: &str, to: &str) {
        self.next_id += 1;
        self.rows.push(Row {
            id: self.next_id,
            from: TextEdit::new(from),
            to: TextEdit::new(to),
        });
    }

    /// An empty dictionary greets you with a row to fill, not a blank void.
    fn keep_one_row(&mut self) {
        if self.rows.is_empty() {
            self.push("", "");
        }
    }

    /// Only complete rows leave the window; blanks are drafts, not data.
    fn complete(&self) -> Vec<Replacement> {
        self.rows
            .iter()
            .filter(|row| !row.from.text.trim().is_empty())
            .map(|row| Replacement {
                from: row.from.text.to_string(),
                to: row.to.text.to_string(),
            })
            .collect()
    }

    // ---- what the controls do -----------------------------------------

    fn add_row(&mut self, tx: &mut Tx) {
        self.push("", "");
        tx.focus(from_key(self.next_id), true);
    }

    fn delete_row(&mut self, index: usize, tx: &mut Tx) {
        self.rows.remove(index);
        self.keep_one_row();
        self.edited(tx);
    }

    /// Enter walks the natural path: misheard → corrected → next rule.
    fn next_rule(&mut self, index: usize, tx: &mut Tx) {
        match self.rows.get(index + 1) {
            Some(row) => tx.focus(from_key(row.id), true),
            None => self.add_row(tx),
        }
    }

    fn edited(&mut self, tx: &mut Tx) {
        self.save_at = Some(tx.clock() + SAVE_AFTER);
        self.preview_soon(tx);
    }

    fn preview_soon(&mut self, tx: &mut Tx) {
        self.preview_at = Some(tx.clock() + PREVIEW_AFTER);
    }

    // ---- what falls due -----------------------------------------------

    fn poll(&mut self, now: f64, tx: &mut Tx) -> bool {
        let mut changed = false;
        if due(&mut self.save_at, now) {
            self.save();
            self.unsay_saved_at = Some(now + SAVED_FOR);
            changed = true;
        }
        if due(&mut self.preview_at, now) {
            self.show_preview();
            changed = true;
        }
        if due(&mut self.unsay_saved_at, now) {
            changed = true;
        }
        for at in [self.save_at, self.preview_at, self.unsay_saved_at]
            .into_iter()
            .flatten()
        {
            tx.wake_at(at);
        }
        if changed {
            // The "Saved" flag fades, though a timer moved it, not a hand.
            tx.animated();
        }
        changed
    }

    fn save(&self) {
        dictionary::save(&self.app, self.complete());
    }

    /// Save an edit still inside its debounce window: the one moment a
    /// reload or a close could silently drop a keystroke.
    fn flush(&mut self) {
        if self.save_at.take().is_some() {
            self.save();
        }
    }

    fn show_preview(&mut self) {
        let heard = &self.try_it.text;
        self.preview =
            (!heard.trim().is_empty()).then(|| dictionary::apply(&self.complete(), heard));
    }
}

/// Has this deadline passed? Clears it if so.
fn due(deadline: &mut Option<f64>, now: f64) -> bool {
    deadline.take_if(|at| *at <= now).is_some()
}

fn from_key(id: u64) -> String {
    format!("from-{id}")
}

fn to_key(id: u64) -> String {
    format!("to-{id}")
}

// ---- the view ---------------------------------------------------------

static PLUS: Icon = Icon {
    name: "plus",
    view: 16.0,
    body: r#"<path fill="currentColor" d="M8.75 3.75a.75.75 0 0 0-1.5 0v3.5h-3.5a.75.75 0 0 0 0 1.5h3.5v3.5a.75.75 0 0 0 1.5 0v-3.5h3.5a.75.75 0 0 0 0-1.5h-3.5v-3.5Z"/>"#,
};
static ARROW: Icon = Icon {
    name: "arrow-right",
    view: 16.0,
    body: r#"<path fill="currentColor" fill-rule="evenodd" clip-rule="evenodd" d="M2 8a.75.75 0 0 1 .75-.75h8.69L8.22 4.03a.75.75 0 0 1 1.06-1.06l4.5 4.5a.75.75 0 0 1 0 1.06l-4.5 4.5a.75.75 0 0 1-1.06-1.06l3.22-3.22H2.75A.75.75 0 0 1 2 8Z"/>"#,
};
static CROSS: Icon = Icon {
    name: "x-mark",
    view: 16.0,
    body: r#"<path fill="currentColor" d="M5.28 4.22a.75.75 0 0 0-1.06 1.06L6.94 8l-2.72 2.72a.75.75 0 1 0 1.06 1.06L8 9.06l2.72 2.72a.75.75 0 1 0 1.06-1.06L9.06 8l2.72-2.72a.75.75 0 0 0-1.06-1.06L8 6.94 5.28 4.22Z"/>"#,
};

fn view(dictionary: &Dictionary, _: &mut Cx<Dictionary>) -> El {
    col()
        .key("dictionary")
        .w_full()
        .h_full()
        .fill(Color::srgb(BACKGROUND))
        .instant_changes()
        .motion(Spring::NONE)
        .child(header(dictionary))
        .child(rules(dictionary))
        .child(try_it(dictionary))
}

fn header(dictionary: &Dictionary) -> El {
    let saved = text("Saved")
        .key("saved")
        .font(TINY)
        .color(Color::srgb(ZINC_500))
        .live_region(LiveRegion::Polite)
        .opacity(if dictionary.unsay_saved_at.is_some() {
            1.0
        } else {
            0.0
        })
        .animated_changes()
        .opacity_motion(Curve::tween(0.5, Easing::cubic(0.4, 0.0, 0.2, 1.0)));
    col()
        .px(20.0)
        .pt(20.0)
        .child(
            row()
                .justify_between()
                .items_baseline()
                .child(
                    text("Dictionary")
                        .role("heading")
                        .font(TextStyle::new(14.0, 600.0).lh(20.0))
                        .color(Color::srgb(ZINC_100)),
                )
                .child(saved),
        )
        .child(
            text(
                "Teach sayit the words the engine mishears. Fixes land on every take, \
                 right before the paste.",
            )
            .font(SMALL)
            .color(Color::srgb(ZINC_400))
            .wrap()
            .mt(4.0),
        )
        .child(
            text("Whole words, any case. Rules apply top to bottom.")
                .font(TINY)
                .color(Color::srgb(ZINC_500))
                .wrap()
                .mt(4.0),
        )
}

fn rules(dictionary: &Dictionary) -> El {
    let rows = dictionary.rows.iter().enumerate();
    col()
        .key("rules-section")
        .label("Rules")
        .mt(16.0)
        .px(20.0)
        .grow(1.0)
        .min_h(0.0)
        .child(
            col()
                .key("rules")
                .role("list")
                .shrink()
                .min_h(0.0)
                .gap(8.0)
                .pb(8.0)
                .scroll(ScrollSpec::default())
                .children(rows.map(|(index, row)| rule(index, row))),
        )
        .child(
            row()
                .key("add")
                .role("button")
                .label("Add rule")
                .self_start()
                .mt(4.0)
                .mb(16.0)
                .h(32.0)
                .pl(6.0)
                .pr(12.0)
                .gap(6.0)
                .items_center()
                .radius(6.0)
                .fill(Color::WHITE.alpha(0.10))
                .hover_fill(Color::WHITE.alpha(0.15))
                .focus_ring(2.0, 2.0, Color::srgb(BLUE_500))
                .on_press(|dictionary: &mut Dictionary, tx: &mut Tx| dictionary.add_row(tx))
                .child(icon(&PLUS, 16.0).color(Color::srgb(ZINC_400)))
                .child(
                    text("Add rule")
                        .font(TextStyle::new(14.0, 500.0).lh(20.0))
                        .color(Color::srgb(ZINC_100)),
                ),
        )
}

fn rule(index: usize, rule: &Row) -> El {
    let to = to_key(rule.id);
    row()
        .key(format!("rule-{}", rule.id))
        .role("listitem")
        .gap(8.0)
        .items_center()
        .child(
            field(&rule.from, "misheard")
                .key(from_key(rule.id))
                .label("Misheard word")
                .grow(1.0)
                .min_w(0.0)
                .on_edit_opt(move |d: &mut Dictionary| Some(&mut d.rows.get_mut(index)?.from))
                .on_input_change(|d: &mut Dictionary, tx: &mut Tx| d.edited(tx))
                .on_submit(move |_: &mut Dictionary, tx| tx.focus(to.clone(), true)),
        )
        .child(icon(&ARROW, 16.0).color(Color::srgb(ZINC_600)))
        .child(
            field(&rule.to, "corrected")
                .key(to_key(rule.id))
                .label("Replace with")
                .grow(1.0)
                .min_w(0.0)
                .on_edit_opt(move |d: &mut Dictionary| Some(&mut d.rows.get_mut(index)?.to))
                .on_input_change(|d: &mut Dictionary, tx: &mut Tx| d.edited(tx))
                .on_submit(move |d: &mut Dictionary, tx| d.next_rule(index, tx)),
        )
        .child(
            el().key("delete")
                .role("button")
                .label("Delete rule")
                .hover_group()
                .size(28.0, 28.0)
                .center()
                .radius(6.0)
                .hover_fill(Color::WHITE.alpha(0.05))
                .focus_ring(2.0, 2.0, Color::srgb(BLUE_500))
                .on_press(move |d: &mut Dictionary, tx: &mut Tx| d.delete_row(index, tx))
                .child(
                    icon(&CROSS, 16.0)
                        .color(Color::srgb(ZINC_500))
                        .group_color(Color::srgb(ZINC_300)),
                ),
        )
}

fn try_it(dictionary: &Dictionary) -> El {
    let (shown, ink) = match &dictionary.preview {
        Some(corrected) => (corrected.as_str(), ZINC_100),
        None => ("The corrected text appears here.", ZINC_500),
    };
    col()
        .key("try-it")
        .px(20.0)
        .pt(16.0)
        .pb(20.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], Color::WHITE.alpha(0.05))
        .border_layout()
        .child(
            text("Try it")
                .font(TextStyle::new(12.0, 500.0).lh(16.0))
                .color(Color::srgb(ZINC_500))
                .mt(5.5)
                .mb(8.5),
        )
        .child(
            field(&dictionary.try_it, "Type what the engine might hear…")
                .key("try")
                .label("Try it")
                .w_full()
                .on_edit(|d: &mut Dictionary| &mut d.try_it)
                .on_input_change(|d: &mut Dictionary, tx: &mut Tx| d.preview_soon(tx)),
        )
        .child(
            col()
                .mt(8.0)
                .px(10.0)
                .py(6.0)
                .radius(6.0)
                .fill(Color::WHITE.alpha(0.04))
                .border(1.0, Color::WHITE.alpha(0.05))
                .child(
                    text(shown)
                        .key("preview")
                        .font(SMALL)
                        .color(Color::srgb(ink))
                        .wrap(),
                ),
        )
}

/// The one text-field treatment, shared by the rule rows and the try-it
/// box. Width stays at the call site; looks live here.
fn field(edit: &TextEdit, placeholder: &str) -> El {
    text_input(edit, SMALL)
        .placeholder(placeholder, Color::srgb(ZINC_600))
        .color(Color::srgb(ZINC_100))
        .h(32.0)
        .px(10.0)
        .py(6.0)
        .radius(6.0)
        .fill(Color::WHITE.alpha(0.05))
        .border(1.0, Color::WHITE.alpha(0.10))
        .focus_within_ring(2.0, -1.0, Color::srgb(BLUE_500))
}
