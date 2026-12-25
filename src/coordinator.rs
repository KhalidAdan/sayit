//! The coordinator: the state machine that makes sayit's decisions,
//! including the engine's metabolism — awake while you dictate, asleep
//! after a few idle minutes (settings.json idle_minutes, default 5), woken
//! by the key itself. The user never manages any of it. The key always works.
//!
//! It is pure. `event` and `tick` take what happened and what time it is,
//! and hand back what to do about it; lib.rs does the doing. Nothing here
//! waits, so a hung microphone or engine can never wedge the key: every
//! stage has a deadline, and the deadline is just another decision.

use crate::gap::{Gap, Stamps};
use crate::hotkey::TriggerMode;
use crate::inject::InjectTiming;
use crate::pill::{reason_for, Failure, Reason, Verdict, Word};
use crate::settings::Settings;
use crate::Take;
use std::time::{Duration, Instant};

/// The coordinator's own seatbelt: whatever happens downstream — hung
/// device, dead engine — this state machine returns to idle. 100s clears
/// transcribe_waiting's 90s patience with room to spare.
const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(100);
/// The WHOLE take wears one too. (Learned the hard way: a hung clipboard
/// after a successful paste wedged the flow *after* the text had landed.)
const TAKE_TIMEOUT: Duration = Duration::from_secs(110);
/// How long the tray says "heard nothing" before its normal idle line.
const HEARD_NOTHING_TRAY: Duration = Duration::from_secs(4);

/// Something happened. Key stamps are wall-clock ms, taken at the OS event.
#[derive(Debug)]
pub enum Event {
    Pressed,
    Released {
        key_up_ms: u64,
    },
    CaptureStarted(Result<(), String>),
    /// `take` is the number the stage was started with: an answer that
    /// outlived its take's deadline is recognised and dropped.
    Transcribed {
        take: u64,
        called_ms: u64,
        result: Result<Take, String>,
    },
    Injected {
        take: u64,
        called_ms: u64,
        result: Result<InjectTiming, String>,
    },
    EngineWaking,
    EngineReady,
    EngineSleeping,
    KeepAwake(bool),
    /// The user picked another trigger key: the new hint for the tray.
    #[allow(dead_code)] // Only Windows has a key to pick.
    TriggerChanged(String),
    /// An update is downloaded and staged; it applies on the next launch.
    #[allow(dead_code)] // Only Linux stages; Windows runs an installer.
    UpdateInstalled(String),
    PipelineError(String),
}

/// Something to do. In order, and none of them may block the coordinator.
#[derive(Debug)]
pub enum Effect {
    StartEngine,
    SleepEngine,
    StartCapture,
    Transcribe { take: u64, key_up_ms: u64 },
    Inject { take: u64, text: String },
    Trigger(TriggerMode),
    Tray(String),
    Pill(Word),
    Sound(&'static str),
    LogGap(Box<Gap>),
}

/// The two clocks a decision needs: `at` times the deadlines (it never
/// jumps), `ms` is the wall clock the key stamps use.
#[derive(Clone, Copy)]
pub struct Now {
    pub at: Instant,
    pub ms: u64,
}

#[derive(Debug)]
enum Phase {
    Idle,
    /// The mic is opening. A release that outruns it (a sub-100ms tap)
    /// waits here; dropping it once left the mic recording forever.
    Starting {
        released: Option<u64>,
    },
    Recording,
    Transcribing {
        give_up: Instant,
        whole_take: Instant,
        at: Stamps,
    },
    Injecting {
        give_up: Instant,
        at: Stamps,
        take: Take,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Engine {
    Sleeping,
    Waking,
    Ready,
}

pub struct Coordinator {
    phase: Phase,
    engine: Engine,
    keep_awake: bool,
    /// Zero = never sleep, same as keep_awake.
    idle_limit: Duration,
    trigger_hint: String,
    update_ready: Option<String>,
    last_gap_ms: Option<i64>,
    /// The last take's failure. The tray's idle line keeps it until a take
    /// gets through (text typed, or an honest "heard nothing").
    last_failure: Option<Reason>,
    /// The current take's number.
    take: u64,

    // The pending "later"s. Each is a moment to act, or None.
    sleep_engine: Option<Instant>,
    hide_pill: Option<Instant>,
    revert_tray: Option<Instant>,

    /// Decided but not handed out yet.
    effects: Vec<Effect>,
}

impl Coordinator {
    pub fn new(saved: &Settings, trigger_hint: String) -> Self {
        Self {
            phase: Phase::Idle,
            engine: Engine::Waking, // boot starts the engine
            keep_awake: saved.keep_awake,
            idle_limit: Duration::from_secs(saved.idle_minutes.saturating_mul(60)),
            trigger_hint,
            update_ready: None,
            last_gap_ms: None,
            last_failure: None,
            take: 0,
            sleep_engine: None,
            hide_pill: None,
            revert_tray: None,
            effects: Vec::new(),
        }
    }

    /// When `tick` next has something to do.
    pub fn next_deadline(&self) -> Option<Instant> {
        let give_up = match self.phase {
            Phase::Transcribing { give_up, .. } | Phase::Injecting { give_up, .. } => Some(give_up),
            _ => None,
        };
        [give_up, self.sleep_engine, self.hide_pill, self.revert_tray]
            .into_iter()
            .flatten()
            .min()
    }

    pub fn tick(&mut self, now: Now) -> Vec<Effect> {
        let due = |later: Option<Instant>| later.is_some_and(|at| at <= now.at);
        match self.phase {
            Phase::Transcribing { give_up, .. } if give_up <= now.at => {
                self.fail(Failure::TranscribeTimeout, now)
            }
            Phase::Injecting { give_up, .. } if give_up <= now.at => {
                self.fail(Failure::InjectTimeout, now)
            }
            _ => {}
        }
        if due(self.hide_pill) {
            self.pill(Word::Hidden);
        }
        if due(self.revert_tray) {
            self.revert_tray = None;
            self.refresh_idle(now);
        }
        if due(self.sleep_engine) {
            self.sleep_engine = None;
            self.effects.push(Effect::SleepEngine);
        }
        std::mem::take(&mut self.effects)
    }

    pub fn event(&mut self, event: Event, now: Now) -> Vec<Effect> {
        match event {
            Event::Pressed => self.pressed(),
            Event::Released { key_up_ms } => self.released(key_up_ms, now),
            Event::CaptureStarted(result) => self.capture_started(result, now),
            Event::Transcribed {
                take,
                called_ms,
                result,
            } if take == self.take => self.transcribed(called_ms, result, now),
            Event::Injected {
                take,
                called_ms,
                result,
            } if take == self.take => self.injected(called_ms, result, now),
            // A stage that answered after its take was given up on.
            Event::Transcribed { .. } | Event::Injected { .. } => {}

            Event::EngineReady if self.engine == Engine::Ready => {}
            Event::EngineReady => {
                println!("[sayit] engine ready — dictation live");
                self.engine = Engine::Ready;
                self.refresh_idle(now);
            }
            Event::EngineWaking => {
                self.engine = Engine::Waking;
                self.refresh_idle(now);
            }
            Event::EngineSleeping => {
                self.engine = Engine::Sleeping;
                self.refresh_idle(now);
            }
            Event::KeepAwake(true) => {
                self.keep_awake = true;
                self.sleep_engine = None;
                // Pinning awake while asleep also wakes it: the user asked
                // for a hot engine, give them one.
                if self.engine == Engine::Sleeping {
                    self.effects.push(Effect::StartEngine);
                }
            }
            Event::KeepAwake(false) => {
                self.keep_awake = false;
                if matches!(self.phase, Phase::Idle) {
                    self.arm_sleep(now);
                }
            }
            // The tray line is already written; this keeps the "ready —
            // hold F7 to dictate" hint right for every redraw after it.
            Event::TriggerChanged(hint) => self.trigger_hint = hint,
            Event::UpdateInstalled(version) => {
                self.update_ready = Some(version);
                self.refresh_idle(now);
            }
            Event::PipelineError(why) => {
                eprintln!("[sayit] pipeline error: {why}");
                self.tray("error — check logs");
            }
        }
        std::mem::take(&mut self.effects)
    }

    // ---- the pipeline ---------------------------------------------------

    /// Key went down. From idle the press ALWAYS records — engine awake or
    /// not. Capture needs no engine; only transcription does, and it knows
    /// how to wait. Refusal is reserved for mid-pipeline presses.
    fn pressed(&mut self) {
        if !matches!(self.phase, Phase::Idle) {
            return self.effects.push(Effect::Sound("refuse"));
        }
        self.phase = Phase::Starting { released: None };
        self.sleep_engine = None;
        if self.engine == Engine::Sleeping {
            self.engine = Engine::Waking;
            self.effects.push(Effect::StartEngine);
        }
        self.effects.push(Effect::StartCapture);
    }

    fn capture_started(&mut self, result: Result<(), String>, now: Now) {
        let Phase::Starting { released } = self.phase else {
            return;
        };
        if let Err(why) = result {
            return self.fail(Failure::Capture(&why), now);
        }
        self.enter(Phase::Recording);
        self.effects.push(Effect::Trigger(TriggerMode::Recording));
        self.tray("listening…");
        self.pill(Word::Recording);
        self.effects.push(Effect::Sound("press"));
        if let Some(key_up_ms) = released {
            self.released(key_up_ms, now);
        }
    }

    /// Key came up. Any release that ends no take is ignored.
    fn released(&mut self, key_up_ms: u64, now: Now) {
        match &mut self.phase {
            Phase::Starting { released } => *released = Some(key_up_ms),
            Phase::Recording => {
                self.take += 1;
                self.enter(Phase::Transcribing {
                    give_up: now.at + TRANSCRIBE_TIMEOUT,
                    whole_take: now.at + TAKE_TIMEOUT,
                    at: Stamps {
                        key_up: key_up_ms,
                        entered: now.ms,
                        ..Stamps::default()
                    },
                });
                self.effects.push(Effect::Trigger(TriggerMode::Busy));
                self.tray("thinking…");
                self.pill(Word::Thinking);
                self.effects.push(Effect::Transcribe {
                    take: self.take,
                    key_up_ms,
                });
            }
            _ => {}
        }
    }

    fn transcribed(&mut self, called_ms: u64, result: Result<Take, String>, now: Now) {
        let Phase::Transcribing { whole_take, at, .. } = self.phase else {
            return;
        };
        let take = match result {
            Ok(take) => take,
            Err(why) => return self.fail(Failure::Transcribe(&why), now),
        };
        if take.text.trim().is_empty() {
            // An empty take must be FELT: woosh now; the pill and tray explain.
            self.effects.push(Effect::Sound("refuse"));
            return self.finish(Verdict::HeardNothing, now);
        }
        let text = take.text.clone();
        self.enter(Phase::Injecting {
            give_up: whole_take,
            at: Stamps {
                transcribe_called: called_ms,
                transcribed: now.ms,
                ..at
            },
            take,
        });
        self.tray("typing…");
        self.pill(Word::Typing);
        self.effects.push(Effect::Inject {
            take: self.take,
            text,
        });
    }

    fn injected(&mut self, called_ms: u64, result: Result<InjectTiming, String>, now: Now) {
        let Phase::Injecting { at, take, .. } = &mut self.phase else {
            return;
        };
        let inject = match result {
            Ok(inject) => inject,
            Err(why) => return self.fail(Failure::Inject(&why), now),
        };
        let at = Stamps {
            inject_called: called_ms,
            injected: now.ms,
            ..*at
        };
        let gap = Gap::new(at, std::mem::take(take), inject);
        self.last_gap_ms = Some(gap.felt_ms);
        self.effects.push(Effect::Sound("accept"));
        self.effects.push(Effect::LogGap(Box::new(gap)));
        self.finish(Verdict::Done, now);
    }

    /// A stage failed or never answered. Both end the same way: audible
    /// refusal, back to idle, key usable — and the pill says why.
    fn fail(&mut self, failure: Failure, now: Now) {
        let reason = reason_for(failure);
        eprintln!(
            "[sayit] take failed (pill: {:?}): {failure:?}",
            reason.sentence()
        );
        self.effects.push(Effect::Sound("refuse"));
        self.finish(Verdict::Failed(reason), now);
    }

    /// The take is over: say how it went, then take the pill down once the
    /// verdict has lived its life.
    fn finish(&mut self, verdict: Verdict, now: Now) {
        self.last_failure = match verdict {
            Verdict::Failed(reason) => Some(reason),
            _ => None,
        };
        self.enter(Phase::Idle);
        self.pill(Word::Over(verdict));
        self.hide_pill = Some(now.at + verdict.hide_after());
        if verdict == Verdict::HeardNothing {
            // Say so instead of pretending nothing happened, then revert.
            self.revert_tray = Some(now.at + HEARD_NOTHING_TRAY);
            self.show_idle("heard nothing — mic muted or dead?".into(), now);
        } else {
            self.show_idle(self.idle_line(), now);
        }
    }

    // ---- what the user sees ---------------------------------------------

    fn enter(&mut self, phase: Phase) {
        let name = match phase {
            Phase::Idle => "idle",
            Phase::Starting { .. } => "starting",
            Phase::Recording => "recording",
            Phase::Transcribing { .. } => "transcribing",
            Phase::Injecting { .. } => "injecting",
        };
        println!("[sayit] state: {name}");
        self.phase = phase;
    }

    /// Redraw idle, if that's where we are: a take ended, or there is
    /// engine or update news to tell.
    fn refresh_idle(&mut self, now: Now) {
        if matches!(self.phase, Phase::Idle) {
            self.show_idle(self.idle_line(), now);
        }
    }

    fn show_idle(&mut self, line: String, now: Now) {
        self.effects.push(Effect::Trigger(TriggerMode::Idle));
        self.tray(line);
        self.arm_sleep(now);
    }

    fn idle_line(&self) -> String {
        match self.engine {
            Engine::Sleeping => return "engine sleeping — press to talk".into(),
            Engine::Waking => return "waking up…".into(),
            Engine::Ready => {}
        }
        let line = match (self.last_failure, self.last_gap_ms) {
            (Some(reason), _) => format!("ready — last take failed: {}", reason.sentence()),
            (None, Some(gap)) => format!("ready — last take {gap}ms"),
            (None, None) => format!("ready — {}", self.trigger_hint),
        };
        match &self.update_ready {
            Some(version) => format!("{line} · v{version} ready on restart"),
            None => line,
        }
    }

    fn tray(&mut self, text: impl Into<String>) {
        self.effects.push(Effect::Tray(text.into()));
    }

    /// Any newer word cancels a pending hide: the next press dismisses a
    /// notice early.
    fn pill(&mut self, word: Word) {
        self.hide_pill = None;
        self.effects.push(Effect::Pill(word));
    }

    /// Armed on every return to idle, cancelled by the next press. If it
    /// ever fires, the engine sleeps — invisibly, announced only by the tray.
    fn arm_sleep(&mut self, now: Now) {
        let stay_up = self.keep_awake || self.idle_limit.is_zero() || self.engine != Engine::Ready;
        self.sleep_engine = if stay_up {
            None
        } else {
            now.at.checked_add(self.idle_limit)
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A coordinator with a clock the test moves by hand, writing down
    /// every effect as one short line.
    struct Rig {
        coordinator: Coordinator,
        start: Instant,
        ms: u64,
        seen: Vec<String>,
    }

    impl Rig {
        /// Booted, engine warm, nothing dictated yet.
        fn ready() -> Self {
            let mut rig = Self {
                coordinator: Coordinator::new(&Settings::default(), "hold F9 to dictate".into()),
                start: Instant::now(),
                ms: 0,
                seen: Vec::new(),
            };
            rig.send(Event::EngineReady);
            rig.seen.clear();
            rig
        }

        fn now(&self) -> Now {
            Now {
                at: self.start + Duration::from_millis(self.ms),
                ms: 1_000_000 + self.ms,
            }
        }

        fn send(&mut self, event: Event) {
            let effects = self.coordinator.event(event, self.now());
            self.write_down(effects);
        }

        /// Let time pass, stopping at every deadline on the way as the real
        /// driver does.
        fn pass(&mut self, duration: Duration) {
            let end = self.ms + duration.as_millis() as u64;
            while let Some(at) = self.coordinator.next_deadline() {
                let due = (at - self.start).as_millis() as u64;
                if due > end {
                    break;
                }
                self.ms = due.max(self.ms);
                let effects = self.coordinator.tick(self.now());
                self.write_down(effects);
            }
            self.ms = end;
        }

        fn write_down(&mut self, effects: Vec<Effect>) {
            self.seen
                .extend(effects.into_iter().map(|effect| match effect {
                    Effect::Trigger(mode) => format!("trigger {mode:?}"),
                    Effect::Tray(text) => format!("tray {text}"),
                    Effect::Pill(word) => format!("pill {word:?}"),
                    Effect::Sound(slot) => format!("sound {slot}"),
                    Effect::Transcribe { take, .. } => format!("transcribe {take}"),
                    Effect::Inject { take, text } => format!("inject {take} {text}"),
                    Effect::LogGap(gap) => format!("gap {}", gap.felt_ms),
                    other => format!("{other:?}"),
                }));
        }

        /// Everything done since the last look.
        fn seen(&mut self) -> Vec<String> {
            std::mem::take(&mut self.seen)
        }

        fn hold(&mut self) {
            self.send(Event::Pressed);
            self.send(Event::CaptureStarted(Ok(())));
        }

        fn release(&mut self) {
            let key_up_ms = self.now().ms;
            self.send(Event::Released { key_up_ms });
        }

        fn transcribed(&mut self, take: u64, result: Result<&str, &str>) {
            let result = result.map_err(String::from).map(|text| Take {
                text: text.into(),
                ..Take::default()
            });
            let called_ms = self.now().ms;
            self.send(Event::Transcribed {
                take,
                called_ms,
                result,
            });
        }

        fn injected(&mut self, take: u64, result: Result<(), &str>) {
            let result = result
                .map_err(String::from)
                .map(|()| InjectTiming::default());
            let called_ms = self.now().ms;
            self.send(Event::Injected {
                take,
                called_ms,
                result,
            });
        }
    }

    const MS: Duration = Duration::from_millis(1);
    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    fn one_whole_take() {
        let mut rig = Rig::ready();
        rig.send(Event::Pressed);
        assert_eq!(rig.seen(), ["StartCapture"]);
        rig.send(Event::CaptureStarted(Ok(())));
        assert_eq!(
            rig.seen(),
            [
                "trigger Recording",
                "tray listening…",
                "pill Recording",
                "sound press"
            ]
        );
        rig.pass(MS * 900);
        rig.release();
        assert_eq!(
            rig.seen(),
            [
                "trigger Busy",
                "tray thinking…",
                "pill Thinking",
                "transcribe 1"
            ]
        );
        rig.pass(MS * 250);
        rig.transcribed(1, Ok("hello"));
        assert_eq!(
            rig.seen(),
            ["tray typing…", "pill Typing", "inject 1 hello"]
        );
        rig.pass(MS * 80);
        rig.injected(1, Ok(()));
        assert_eq!(
            rig.seen(),
            [
                "sound accept",
                "gap 330",
                "pill Over(Done)",
                "trigger Idle",
                "tray ready — last take 330ms",
            ]
        );
        // 200 held + 300 alive + 60 settled.
        rig.pass(MS * 559);
        assert_eq!(rig.seen(), [""; 0]);
        rig.pass(MS);
        assert_eq!(rig.seen(), ["pill Hidden"]);
    }

    #[test]
    fn a_release_that_outruns_the_mic_still_ends_the_take() {
        let mut rig = Rig::ready();
        rig.send(Event::Pressed);
        rig.release();
        assert_eq!(rig.seen(), ["StartCapture"]);
        rig.send(Event::CaptureStarted(Ok(())));
        assert_eq!(rig.seen().last().unwrap(), "transcribe 1");
    }

    #[test]
    fn a_release_after_a_failed_start_ends_nothing() {
        let mut rig = Rig::ready();
        rig.send(Event::Pressed);
        rig.release();
        rig.send(Event::CaptureStarted(Err("no microphone found".into())));
        assert_eq!(
            rig.seen(),
            [
                "StartCapture",
                "sound refuse",
                "pill Over(Failed(NoMic))",
                "trigger Idle",
                "tray ready — last take failed: no mic found",
            ]
        );
    }

    #[test]
    fn presses_mid_pipeline_are_refused() {
        let mut rig = Rig::ready();
        rig.hold();
        rig.release();
        rig.seen();
        rig.send(Event::Pressed);
        assert_eq!(rig.seen(), ["sound refuse"]);
        rig.transcribed(1, Ok("hello"));
        rig.seen();
        rig.send(Event::Pressed);
        assert_eq!(rig.seen(), ["sound refuse"]);
    }

    #[test]
    fn an_empty_take_says_so_then_the_tray_reverts() {
        let mut rig = Rig::ready();
        rig.hold();
        rig.release();
        rig.seen();
        rig.transcribed(1, Ok("  "));
        assert_eq!(
            rig.seen(),
            [
                "sound refuse",
                "pill Over(HeardNothing)",
                "trigger Idle",
                "tray heard nothing — mic muted or dead?",
            ]
        );
        rig.pass(Duration::from_secs(4));
        assert_eq!(
            rig.seen(),
            [
                "pill Hidden",
                "trigger Idle",
                "tray ready — hold F9 to dictate"
            ]
        );
    }

    #[test]
    fn the_next_press_dismisses_a_notice_early() {
        let mut rig = Rig::ready();
        rig.hold();
        rig.release();
        rig.transcribed(1, Err("sidecar returned 500"));
        rig.pass(MS * 1000);
        rig.hold();
        rig.seen();
        // The failed verdict's hide would have landed at 5.26s.
        rig.pass(Duration::from_secs(10));
        assert_eq!(rig.seen(), [""; 0]);
    }

    #[test]
    fn a_failure_stays_in_the_tray_until_a_take_gets_through() {
        let mut rig = Rig::ready();
        rig.hold();
        rig.release();
        rig.transcribed(1, Ok("hello"));
        rig.injected(1, Err("clipboard is locked"));
        assert_eq!(
            rig.seen().last().unwrap(),
            "tray ready — last take failed: couldn't paste the text"
        );
        rig.send(Event::UpdateInstalled("0.8.0".into()));
        assert_eq!(
            rig.seen().last().unwrap(),
            "tray ready — last take failed: couldn't paste the text · v0.8.0 ready on restart"
        );
        rig.hold();
        rig.release();
        rig.transcribed(2, Ok("hello"));
        rig.injected(2, Ok(()));
        assert_eq!(
            rig.seen().last().unwrap(),
            "tray ready — last take 0ms · v0.8.0 ready on restart"
        );
    }

    #[test]
    fn a_silent_engine_cannot_wedge_the_key() {
        let mut rig = Rig::ready();
        rig.hold();
        rig.release();
        rig.seen();
        rig.pass(TRANSCRIBE_TIMEOUT - MS);
        assert_eq!(rig.seen(), [""; 0]);
        rig.pass(MS);
        assert_eq!(
            rig.seen()[..2],
            ["sound refuse", "pill Over(Failed(EngineSilent))"]
        );
        // The next take works, and the old one's late answer is not its own.
        rig.hold();
        rig.release();
        rig.seen();
        rig.transcribed(1, Ok("stale"));
        assert_eq!(rig.seen(), [""; 0]);
        rig.transcribed(2, Ok("fresh"));
        assert_eq!(rig.seen().last().unwrap(), "inject 2 fresh");
    }

    #[test]
    fn a_stuck_paste_ends_with_the_whole_takes_time() {
        let mut rig = Rig::ready();
        rig.hold();
        rig.release();
        rig.pass(Duration::from_secs(95));
        rig.transcribed(1, Ok("hello"));
        rig.seen();
        rig.pass(Duration::from_secs(15) - MS);
        assert_eq!(rig.seen(), [""; 0]);
        rig.pass(MS);
        assert_eq!(
            rig.seen()[..2],
            ["sound refuse", "pill Over(Failed(PasteStuck))"]
        );
    }

    #[test]
    fn the_engine_sleeps_when_idle_and_the_key_wakes_it() {
        let mut rig = Rig::ready();
        rig.pass(MINUTE * 5);
        assert_eq!(rig.seen(), ["SleepEngine"]);
        rig.send(Event::EngineSleeping);
        assert_eq!(
            rig.seen(),
            ["trigger Idle", "tray engine sleeping — press to talk"]
        );
        rig.send(Event::Pressed);
        assert_eq!(rig.seen(), ["StartEngine", "StartCapture"]);
        // Ready mid-take is news for later, not for now.
        rig.send(Event::EngineWaking);
        rig.send(Event::CaptureStarted(Ok(())));
        rig.seen();
        rig.send(Event::EngineReady);
        assert_eq!(rig.seen(), [""; 0]);
    }

    #[test]
    fn a_take_holds_the_engine_awake() {
        let mut rig = Rig::ready();
        rig.pass(MINUTE * 4);
        rig.hold();
        rig.seen();
        rig.pass(MINUTE * 30);
        assert_eq!(rig.seen(), [""; 0]);
    }

    #[test]
    fn keep_awake_pins_the_engine() {
        let mut rig = Rig::ready();
        rig.send(Event::KeepAwake(true));
        rig.pass(MINUTE * 60);
        assert_eq!(rig.seen(), [""; 0]);
        rig.send(Event::KeepAwake(false));
        rig.pass(MINUTE * 5);
        assert_eq!(rig.seen(), ["SleepEngine"]);
        rig.send(Event::EngineSleeping);
        rig.seen();
        rig.send(Event::KeepAwake(true));
        assert_eq!(rig.seen(), ["StartEngine"]);
    }

    #[test]
    fn zero_idle_minutes_means_never() {
        let saved = Settings {
            idle_minutes: 0,
            ..Settings::default()
        };
        let mut rig = Rig::ready();
        rig.coordinator = Coordinator::new(&saved, String::new());
        rig.send(Event::EngineReady);
        rig.seen();
        rig.pass(MINUTE * 600);
        assert_eq!(rig.seen(), [""; 0]);
    }

    #[test]
    fn a_new_trigger_key_shows_in_the_next_idle_line() {
        let mut rig = Rig::ready();
        rig.send(Event::TriggerChanged("hold F7 to dictate".into()));
        assert_eq!(rig.seen(), [""; 0]);
        rig.send(Event::EngineWaking);
        rig.send(Event::EngineReady);
        assert_eq!(
            rig.seen().last().unwrap(),
            "tray ready — hold F7 to dictate"
        );
    }
}
