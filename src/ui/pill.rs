//! The pill: sayit's one piece of always-visible UI, allowed by the north
//! star because it answers "is this thing hearing me?" without the user
//! looking away. Capture reports the mic's peak every 50ms while
//! recording; this draws the last few seconds as bars sliding left —
//! content, not decoration: the bars ARE the mic signal.
//!
//! After release the pill has a short life, so the wait and the outcome
//! are visible too: thinking → done / heard nothing / failed → gone. The
//! coordinator sends its word (what the pipeline is doing) and decides when
//! the pill goes. This module decides what it SHOWS, from that word plus
//! one piece of evidence only it has: whether mic levels are still
//! arriving. The durations both sides agree on live in pill.rs.

use crate::pill::{Verdict, Word, FADE, MIC_QUIET, THINKING_MIN};
use crate::ui::look::rgb;
use crate::App;
use rune::{
    canvas, el, row, text, Color, Cx, Display, Easing, El, LiveRegion, OverlayHandle,
    OverlayPlacement, OverlaySpec, Shadow, Shape, Spring, TextStyle, Tx,
};
use std::time::Duration;

const WIDTH: f32 = 280.0;
const HEIGHT: f32 = 64.0;
/// Physical pixels between the pill and the bottom of the screen.
const BOTTOM_GAP: f64 = 96.0;

const BARS: usize = 36;
const BARS_WIDTH: f32 = WIDTH - 32.0;
const BARS_HEIGHT: f32 = HEIGHT - 26.0;
/// A resting dot's height, as a share of the bars' height.
const REST: f32 = 0.1;
/// One pass of the thinking light, left to right.
const THINK_PERIOD_MS: f32 = 1400.0;

/// The two colours: sayit gold (the bars, the thinking light) and a warm
/// ember red that only a failure ever uses.
const GOLD: [f32; 3] = [232.0, 176.0, 74.0];
const EMBER: [f32; 3] = [240.0, 98.0, 76.0];

/// What the pill draws. The coordinator's words map onto these, except
/// `Typing`, which looks exactly like thinking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    Hidden,
    Recording,
    Thinking,
    Over(Verdict),
}

pub struct Pill {
    /// The coordinator's latest word, and how many it has said. A verdict's
    /// look belongs to one word: a second failure in a row is entered
    /// afresh (its own flash and exit clock) even though it looks the same.
    word: Word,
    said: u64,
    /// What's on the plate right now, since when, and for which word.
    look: Look,
    since: f64,
    entered: u64,
    levels: [f32; BARS],
    /// A level arrived that `poll` hasn't timestamped yet.
    fresh_level: bool,
    last_level_at: f64,
    /// Bar heights at the moment the mic closed: the thinking light eases
    /// down from the voice instead of snapping away from it.
    released: [f32; BARS],
    /// The frame's clock, in seconds.
    now: f64,
}

impl Default for Pill {
    fn default() -> Self {
        Self {
            word: Word::Hidden,
            said: 0,
            look: Look::Hidden,
            since: 0.0,
            entered: 0,
            levels: [0.0; BARS],
            fresh_level: false,
            last_level_at: f64::NEG_INFINITY,
            released: [0.0; BARS],
            now: 0.0,
        }
    }
}

// ---- in: words and levels ---------------------------------------------

/// Add the pill to the app, hidden. It must NEVER take focus, or the paste
/// lands in the wrong place — and since it stays up through the paste, that
/// rule is load-bearing. RUNE's overlays never activate by default
/// (`KeyPolicy::None`). A click on the pill still lands on the pill.
pub fn attach<S: 'static>(host: &mut rune::App<S>) -> OverlayHandle<Pill> {
    let spec = OverlaySpec::new("sayit", (WIDTH, HEIGHT), view)
        .interactive(true)
        .poll(poll);
    host.overlay(spec, Pill::default())
}

/// The coordinator's word: change what the pill says, and show or hide it.
pub fn say(app: &App, word: Word) {
    let pill = app.pill.clone();
    app.pill.update(move |state, tx| {
        state.hear(word);
        tx.request_poll();
        if word == Word::Hidden {
            pill.hide();
            return;
        }
        if word == Word::Recording {
            // Asked at every take: the primary display may have changed.
            let displays = rune::displays();
            if let Some(primary) = displays.iter().find(|display| display.primary) {
                pill.set_placement(Some(bottom_center(primary)));
            }
        }
        pill.show();
    });
}

/// The mic's peak (0..1), every 50ms for exactly as long as it listens.
pub fn level(app: &App, peak: f32) {
    app.pill.update(move |state, tx| {
        state.push_level(peak);
        tx.request_poll();
    });
}

fn bottom_center(display: &Display) -> OverlayPlacement {
    let (width, height) = display.size;
    let [x, y] = place(width, height, display.scale);
    OverlayPlacement::Rect {
        x,
        y,
        width: WIDTH,
        height: HEIGHT,
    }
}

/// The pill's top-left, in points, on a screen given in physical pixels.
fn place(width: u32, height: u32, scale: f64) -> [f32; 2] {
    let x = (f64::from(width) / scale - f64::from(WIDTH)) / 2.0;
    let y = (f64::from(height) - BOTTOM_GAP) / scale - f64::from(HEIGHT);
    [x.max(0.0) as f32, y.max(0.0) as f32]
}

impl Pill {
    fn hear(&mut self, word: Word) {
        // The level history belongs to one take: a new recording starts
        // from a flat line, not from the last take's bars.
        if word == Word::Recording {
            self.levels = [0.0; BARS];
        }
        self.word = word;
        self.said += 1;
    }

    fn push_level(&mut self, peak: f32) {
        self.levels.rotate_left(1);
        // Speech peaks live around 0.05–0.5; sqrt lifts quiet talkers into
        // the visible range without letting shouts clip past the pill.
        self.levels[BARS - 1] = (peak.sqrt() * 1.5).min(1.0);
        self.fresh_level = true;
    }

    // ---- the look: the word, corrected by the mic ---------------------

    /// What the pill should show now — and, when that answer will change on
    /// its own (the mic going quiet, thinking's minimum running out), the
    /// moment to ask again.
    ///
    /// Mic honesty: while the coordinator says "thinking", the mic may
    /// still be open (a release tail). Capture reports a level every 50ms,
    /// silence included, for exactly as long as it listens — so fresh
    /// levels mean an open mic, and an open mic gets the bars, never the
    /// thinking light.
    fn wanted(&self, now: f64) -> (Look, Option<f64>) {
        let quiet_at = self.last_level_at + MIC_QUIET.as_secs_f64();
        let thinking_min = THINKING_MIN.as_secs_f64();
        match self.word {
            Word::Hidden => (Look::Hidden, None),
            Word::Recording => (Look::Recording, None),
            Word::Thinking if now < quiet_at => (Look::Recording, Some(quiet_at)),
            // Transcription returned, so the mic is closed, whatever the
            // levels did (a stray last tick can land just after the stop).
            Word::Thinking | Word::Typing => (Look::Thinking, None),
            // If the take was still showing its bars, or its light came on
            // only just now, let thinking register before the verdict.
            Word::Over(_) if self.look == Look::Recording => {
                (Look::Thinking, Some(now + thinking_min))
            }
            Word::Over(_) if self.look == Look::Thinking && now < self.since + thinking_min => {
                (Look::Thinking, Some(self.since + thinking_min))
            }
            Word::Over(verdict) => (Look::Over(verdict), None),
        }
    }

    fn judge(&mut self, now: f64) -> Option<f64> {
        self.now = now;
        if std::mem::take(&mut self.fresh_level) {
            self.last_level_at = now;
        }
        let (look, ask_again) = self.wanted(now);
        let afresh = matches!(look, Look::Over(_)) && self.entered != self.said;
        if look != self.look || afresh {
            if look == Look::Thinking && self.look == Look::Recording {
                self.released = self.levels;
            }
            self.look = look;
            self.since = now;
            self.entered = self.said;
        }
        ask_again
    }

    /// Milliseconds into the current look.
    fn elapsed_ms(&self) -> f32 {
        ((self.now - self.since) * 1000.0) as f32
    }
}

/// Runs at the start of every frame the pill asked for. A recording draws
/// when a level arrives and a hidden pill draws nothing; only the looks
/// that move by themselves ask for the next frame.
fn poll(pill: &mut Pill, now: f64, tx: &mut Tx) -> bool {
    if let Some(at) = pill.judge(now) {
        tx.wake_at(at);
    }
    if matches!(pill.look, Look::Thinking | Look::Over(_)) {
        tx.wake_after(Duration::ZERO);
    }
    true
}

// ---- out: drawing -----------------------------------------------------

fn view(pill: &Pill, cx: &mut Cx<Pill>) -> El {
    let t = pill.elapsed_ms();
    let still = cx.is_reduced_motion();
    let plate = row()
        .key("pill")
        .size(WIDTH, HEIGHT)
        .radius(HEIGHT / 2.0)
        .center()
        // This module times its own motion, frame by frame.
        .instant_changes()
        .motion(Spring::NONE);
    let calm = rgb([9.0, 9.0, 11.0], 0.88);
    match pill.look {
        Look::Hidden => el().key("nothing"),
        Look::Recording | Look::Thinking => plate
            .fill(calm)
            .border(1.0, Color::WHITE.alpha(0.06))
            .child(bars(|i| pill.bar(i, t, still))),
        Look::Over(verdict) => {
            let plate = match verdict {
                Verdict::Failed(_) => flashed(plate, t, still),
                _ => plate.fill(calm).border(1.0, Color::WHITE.alpha(0.06)),
            };
            let content = match verdict.note() {
                None => bars(|i| done(i, t, still)),
                Some(sentence) => note(verdict, sentence).opacity(arrived(t, still)),
            };
            plate.child(content).opacity(leaving(verdict, t, still))
        }
    }
}

/// The one-line message (heard nothing, or why a take failed).
fn note(verdict: Verdict, sentence: &'static str) -> El {
    let failed = matches!(verdict, Verdict::Failed(_));
    // Zinc-100 for a failure; zinc-300 otherwise: heard nothing is news,
    // not an alarm.
    let ink = if failed { 0xf4f4f5 } else { 0xd4d4d8 };
    row()
        .key("note")
        .role("status")
        .live_region(LiveRegion::Polite)
        .w_full()
        .px(24.0)
        .gap(8.0)
        .center()
        .children(failed.then(|| el().size(6.0, 6.0).radius(3.0).fill(rgb(EMBER, 1.0))))
        .child(
            text(sentence)
                .font(TextStyle::new(14.0, 500.0).lh(14.0))
                .color(Color::srgb(ink))
                .truncate(),
        )
}

/// Failed: one warm-red flash, settling to a faint ember ring that stays
/// for the whole notice — a glance at second three still says "that one
/// failed".
fn flashed(plate: El, t: f32, still: bool) -> El {
    let settled = if still {
        1.0
    } else {
        Easing::EASE_OUT.eval(clamp01(t / 600.0))
    };
    let to = |from: f32, to: f32| mix(from, to, settled);
    plate
        .fill(rgb(
            [to(58.0, 9.0), to(22.0, 9.0), to(18.0, 11.0)],
            to(0.92, 0.88),
        ))
        .border(1.0, rgb(EMBER, to(0.95, 0.4)))
        .box_shadow(Shadow {
            blur: to(28.0, 0.0),
            color: rgb(EMBER, to(0.45, 0.0)),
            inset: true,
            ..Shadow::default()
        })
}

fn arrived(t: f32, still: bool) -> f32 {
    if still {
        1.0
    } else {
        Easing::EASE_OUT.eval(clamp01(t / 120.0))
    }
}

/// Every verdict leaves the same way: a fade that ends exactly at the end
/// of its life, just before the window hides. Reduced motion still clears
/// the plate the instant its life is up, so the window never hides on a lit
/// frame.
fn leaving(verdict: Verdict, t: f32, still: bool) -> f32 {
    let left = verdict.life().as_secs_f32() * 1000.0 - t;
    if still {
        return if left > 0.0 { 1.0 } else { 0.0 };
    }
    1.0 - Easing::EASE_IN.eval(clamp01(1.0 - left / (FADE.as_secs_f32() * 1000.0)))
}

/// The row of bars; `bar` gives each one's height (a share of the row) and
/// alpha. Every look is drawn in the same hand.
fn bars(bar: impl Fn(usize) -> (f32, f32)) -> El {
    let gap = BARS_WIDTH / BARS as f32;
    let width = (gap * 0.55).max(2.0);
    let mut shape = Shape::new();
    for i in 0..BARS {
        let (height, alpha) = bar(i);
        if alpha > 0.0 {
            let height = (height * BARS_HEIGHT).max(2.0);
            let x = i as f32 * gap + (gap - width) / 2.0;
            let y = (BARS_HEIGHT - height) / 2.0;
            shape = shape.rounded_rect([x, y, width, height], width / 2.0, rgb(GOLD, alpha));
        }
    }
    // Unsnapped, so the light glides instead of stepping pixel by pixel.
    canvas(shape)
        .key("bars")
        .size(BARS_WIDTH, BARS_HEIGHT)
        .pixel_snap(false)
}

impl Pill {
    /// Recording: the voice. Thinking: eased from the voice's last shape
    /// into the thinking row.
    fn bar(&self, i: usize, t: f32, still: bool) -> (f32, f32) {
        // sayit gold, older bars fading — recency reads left-to-right.
        let recording = 0.35 + 0.65 * (i as f32 / BARS as f32);
        if self.look == Look::Recording {
            return (self.levels[i], recording);
        }
        let (height, alpha) = thinking(i, t, still);
        let k = if still {
            1.0
        } else {
            ease_out(clamp01(t / 200.0))
        };
        (mix(self.released[i], height, k), mix(recording, alpha, k))
    }
}

/// Thinking: a soft swell of light glides left to right through a resting
/// row of dots, once every THINK_PERIOD_MS — "working", without the
/// frantic. Still (reduced motion): the swell rests in the middle.
fn thinking(i: usize, t: f32, still: bool) -> (f32, f32) {
    let u = across(i);
    // The crest starts and ends off the pill, so each pass enters and leaves.
    let crest = if still {
        0.5
    } else {
        t % THINK_PERIOD_MS / THINK_PERIOD_MS * 1.6 - 0.3
    };
    let glow = bump((u - crest) / 0.14);
    (REST + 0.22 * glow, 0.3 + 0.6 * glow)
}

/// Done: the row lights up full gold and clears from the middle out, the
/// front brightest as it passes; the plate's own fade finishes the job.
/// Still: the lit row, then gone.
fn done(i: usize, t: f32, still: bool) -> (f32, f32) {
    if still {
        return (REST, 1.0);
    }
    let d = (across(i) - 0.5).abs() * 2.0; // 0 at the middle, 1 at the ends
    let front = ease_out(clamp01(t / 240.0)) * 1.15;
    let edge = bump((d - front) / 0.1);
    let left = clamp01((d - front + 0.12) / 0.12); // 0 once the front has passed
    (REST + 0.3 * edge, (0.75 + 0.25 * edge) * left)
}

/// Where bar `i` sits, 0 at the left end to 1 at the right.
fn across(i: usize) -> f32 {
    i as f32 / (BARS - 1) as f32
}

fn bump(x: f32) -> f32 {
    (-x * x).exp()
}

fn clamp01(x: f32) -> f32 {
    x.clamp(0.0, 1.0)
}

fn mix(a: f32, b: f32, k: f32) -> f32 {
    a + (b - a) * k
}

fn ease_out(x: f32) -> f32 {
    1.0 - (1.0 - x).powi(3)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pill::Reason;

    const FAILED: Word = Word::Over(Verdict::Failed(Reason::EngineSilent));

    fn hear(pill: &mut Pill, word: Word, now: f64) {
        pill.hear(word);
        pill.judge(now);
    }

    fn level(pill: &mut Pill, now: f64) {
        pill.push_level(0.25);
        pill.judge(now);
    }

    /// A pill at t=1.0 whose key just went up, last level at 1.0.
    fn released() -> Pill {
        let mut pill = Pill::default();
        hear(&mut pill, Word::Recording, 0.0);
        level(&mut pill, 1.0);
        hear(&mut pill, Word::Thinking, 1.0);
        pill
    }

    #[test]
    fn an_open_mic_keeps_the_bars_after_key_up() {
        let mut pill = released();
        assert_eq!(pill.look, Look::Recording);
        level(&mut pill, 1.1);
        pill.judge(1.2);
        assert_eq!(pill.look, Look::Recording);
        pill.judge(1.26);
        assert_eq!(pill.look, Look::Thinking);
    }

    #[test]
    fn levels_that_resume_bring_the_bars_back() {
        let mut pill = released();
        pill.judge(1.3);
        assert_eq!(pill.look, Look::Thinking);
        level(&mut pill, 1.35);
        assert_eq!(pill.look, Look::Recording);
    }

    #[test]
    fn typing_means_the_mic_is_closed_whatever_the_levels_did() {
        let mut pill = released();
        hear(&mut pill, Word::Typing, 1.05);
        assert_eq!(pill.look, Look::Thinking);
        level(&mut pill, 1.06);
        assert_eq!(pill.look, Look::Thinking);
    }

    #[test]
    fn a_verdict_lets_thinking_register_first() {
        let mut pill = released();
        hear(&mut pill, Word::Over(Verdict::Done), 1.05);
        assert_eq!(pill.look, Look::Thinking);
        pill.judge(1.2);
        assert_eq!(pill.look, Look::Thinking);
        pill.judge(1.26);
        assert_eq!(pill.look, Look::Over(Verdict::Done));
    }

    #[test]
    fn a_long_think_yields_to_the_verdict_at_once() {
        let mut pill = released();
        pill.judge(1.2);
        hear(&mut pill, Word::Over(Verdict::Done), 3.0);
        assert_eq!(pill.look, Look::Over(Verdict::Done));
    }

    #[test]
    fn a_second_failure_in_a_row_starts_over() {
        let mut pill = Pill::default();
        hear(&mut pill, FAILED, 1.0);
        assert_eq!(pill.since, 1.0);
        pill.judge(2.0);
        assert_eq!(pill.since, 1.0);
        hear(&mut pill, FAILED, 3.0);
        assert_eq!(pill.since, 3.0);
    }

    #[test]
    fn a_new_recording_starts_from_a_flat_line() {
        let mut pill = released();
        assert_eq!(pill.levels[BARS - 1], 0.75);
        hear(&mut pill, Word::Recording, 2.0);
        assert_eq!(pill.levels, [0.0; BARS]);
    }

    #[test]
    fn every_verdict_is_gone_exactly_when_its_life_is_up() {
        for verdict in [
            Verdict::Done,
            Verdict::HeardNothing,
            Verdict::Failed(Reason::Unknown),
        ] {
            let life = verdict.life().as_millis() as f32;
            for still in [false, true] {
                assert_eq!(leaving(verdict, life - 160.0, still), 1.0);
                assert!(leaving(verdict, life, still) < 0.001);
                assert!(leaving(verdict, life + 60.0, still) < 0.001);
            }
        }
    }

    #[test]
    fn sits_ninety_six_physical_pixels_above_the_bottom() {
        assert_eq!(place(1920, 1080, 1.0), [820.0, 920.0]);
        // At 200% the same gap is 48 points: (2160 - 96) / 2 - 64.
        assert_eq!(place(3840, 2160, 2.0), [820.0, 968.0]);
    }

    #[test]
    fn a_tiny_screen_still_gets_the_pill() {
        assert_eq!(place(200, 100, 1.0), [0.0, 0.0]);
    }
}
