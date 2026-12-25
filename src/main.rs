//! sayit — the key that listens.
//!
//! One process, no web view. Rust modules own the four pipeline stages
//! (hotkey, capture, transcribe, inject) because that's where the OS is;
//! coordinator.rs owns the state machine and decides what happens next;
//! ui/ draws the pill and the two windows; the sidecar thinks. This file
//! holds what they share and carries out the coordinator's decisions.

// Prevents an additional console window on Windows release builds.
#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod autostart;
mod capture;
mod coordinator;
mod credits;
mod dictionary;
mod engine;
mod gap;
mod hotkey;
mod inject;
mod paths;
mod pill;
mod platform;
mod settings;
mod setup;
mod sidecar;
mod silence;
mod sounds;
mod transcribe;
mod ui;
mod update;

use coordinator::{Coordinator, Effect, Event, Now};
use platform::{Current, Platform};
use std::future::Future;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;

/// Everything sayit owns. There is one of these, shared by every thread.
struct Sayit {
    /// The coordinator's inbox. Use `tell`.
    events: Sender<Event>,
    capture: capture::CaptureState,
    sidecar: sidecar::Sidecar,
    ready: sidecar::Ready,
    sounds: sounds::Sounds,
    /// The tray's microphone pick. None = system default.
    microphone: Mutex<Option<String>>,
    rules: dictionary::Rules,
    hotkey: hotkey::HotkeyControl,
    setup: setup::SetupState,
    platform: Current,
    dictionary_window: rune::AppHandle<ui::dictionary::Dictionary>,
    setup_window: rune::AppHandle<ui::setup::Setup>,
    pill: rune::OverlayHandle<ui::pill::Pill>,
}

type App = Arc<Sayit>;

impl Sayit {
    /// Tell the coordinator something happened. Never waits.
    fn tell(&self, event: Event) {
        let _ = self.events.send(event);
    }

    fn quit(&self) {
        self.dictionary_window.quit();
    }
}

/// Runs the few async jobs (they are all HTTP).
static RUNTIME: LazyLock<tokio::runtime::Runtime> =
    LazyLock::new(|| tokio::runtime::Runtime::new().expect("cannot start the async runtime"));

fn spawn(job: impl Future<Output = ()> + Send + 'static) {
    RUNTIME.spawn(job);
}

/// Blocking work (a paste, a device probe) on a thread that may block.
async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    RUNTIME
        .spawn_blocking(job)
        .await
        .map_err(|e| e.to_string())?
}

fn main() {
    // The Linux A/B updater probes a staged binary with this flag; it must
    // exit before touching anything.
    if std::env::args_os().any(|arg| arg == "--update-probe") {
        return;
    }
    if let Err(error) = Current::update_preflight() {
        eprintln!("[update] rollback preflight failed: {error}");
    }
    Current::pre_launch();
    if !Current::acquire_single_instance() {
        eprintln!("[sayit] another sayit is already running — not starting a second engine");
        return;
    }
    let platform = match Current::init() {
        Ok(platform) => platform,
        Err(e) => {
            eprintln!("[sayit] platform init failed: {e}");
            return;
        }
    };

    let saved = settings::load();
    let (events, inbox) = channel();
    if let Err(e) = rune::set_app_icon(include_bytes!("../icons/128x128@2x.png")) {
        eprintln!("[sayit] window icon failed: {e}");
    }
    // The dictionary's window hosts the event loop; the setup window and the
    // pill join it. All three start hidden: sayit lives in the tray.
    let mut host = ui::dictionary::window();
    let setup_window = ui::setup::window();
    let app = Arc::new(Sayit {
        events,
        capture: capture::CaptureState::default(),
        sidecar: sidecar::Sidecar::default(),
        ready: sidecar::Ready::default(),
        sounds: sounds::start(),
        microphone: Mutex::new(saved.microphone.clone()),
        rules: dictionary::Rules(Mutex::new(saved.replacements.clone())),
        hotkey: hotkey::HotkeyControl::default(),
        setup: setup::SetupState::default(),
        platform,
        dictionary_window: host.handle(),
        setup_window: setup_window.handle(),
        pill: ui::pill::attach(&mut host),
    });
    app.sounds.set_completion_voice(saved.completion_voice);
    ui::setup::attach(&mut host, setup_window, &app);

    if let Err(e) = app.platform.build_tray(&app, &saved) {
        eprintln!("[sayit] tray failed: {e}");
        return;
    }
    let coordinator = Coordinator::new(&saved, Current::trigger_hint());
    std::thread::spawn({
        let app = app.clone();
        move || coordinate(&app, coordinator, &inbox)
    });
    // The rest of the boot waits for the event loop, because claiming a
    // global key needs it running, and then stays off it.
    app.dictionary_window.update_if({
        let app = app.clone();
        move |_, _| {
            std::thread::spawn(move || finish_boot(&app));
            false
        }
    });

    ui::dictionary::run(host, &app);

    // The sidecar is our child; if we exit and leave it running, it squats
    // on the port and half a gig of VRAM forever. The platform would catch
    // it anyway (sidecar.rs) — this is just the polite version that doesn't
    // wait for the OS.
    sidecar::stop(&app);
}

fn finish_boot(app: &App) {
    // The boot decision (stale-engine reap, setup gate, sidecar start)
    // belongs to the backend.
    app.platform.start_normal(app);
    app.platform.start_update_check(app);
    println!("[sayit] trigger: {}", Current::trigger_hint());
    Current::mark_update_healthy();
}

/// The coordinator's thread: take one event (or reach a deadline), decide,
/// do. Decisions happen one at a time, in order.
fn coordinate(app: &App, mut coordinator: Coordinator, inbox: &Receiver<Event>) {
    loop {
        let event = match coordinator.next_deadline() {
            Some(at) => inbox.recv_timeout(at.saturating_duration_since(Instant::now())),
            None => inbox.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        let now = Now {
            at: Instant::now(),
            ms: hotkey::now_ms(),
        };
        let effects = match event {
            Ok(event) => coordinator.event(event, now),
            Err(RecvTimeoutError::Timeout) => coordinator.tick(now),
            Err(RecvTimeoutError::Disconnected) => return,
        };
        for effect in effects {
            perform(app, effect);
        }
    }
}

/// Carry out one decision. The three pipeline stages take as long as they
/// take, so each runs elsewhere and reports back as an event.
fn perform(app: &App, effect: Effect) {
    match effect {
        Effect::StartEngine => {
            if let Err(e) = sidecar::start(app) {
                eprintln!("[sayit] engine failed: {e}");
            }
        }
        Effect::SleepEngine => sidecar::sleep(app),
        Effect::Trigger(mode) => hotkey::set_mode(&app.hotkey, mode),
        Effect::Tray(text) => app.platform.set_tray_status(&text),
        Effect::Pill(word) => ui::pill::say(app, word),
        Effect::Sound(slot) => play_sound(app, slot),
        Effect::LogGap(gap) => gap.log(),
        Effect::StartCapture => {
            let app = app.clone();
            std::thread::spawn(move || app.tell(Event::CaptureStarted(start_capture(&app))));
        }
        Effect::Transcribe { take, key_up_ms } => {
            let app = app.clone();
            spawn(async move {
                let called_ms = hotkey::now_ms();
                let result = stop_and_transcribe(&app, key_up_ms).await;
                app.tell(Event::Transcribed {
                    take,
                    called_ms,
                    result,
                });
            });
        }
        Effect::Inject { take, text } => {
            let app = app.clone();
            spawn(async move {
                let called_ms = hotkey::now_ms();
                let paste = app.clone();
                let result = blocking(move || paste.platform.inject(&text)).await;
                app.tell(Event::Injected {
                    take,
                    called_ms,
                    result,
                });
            });
        }
    }
}

fn start_capture(app: &App) -> Result<(), String> {
    // A completion voice from the previous take must be silent before the
    // microphone opens, or feedback becomes the next transcript.
    app.sounds.stop();
    let preferred = app.microphone.lock().unwrap().clone();
    capture::start(app, preferred)
}

fn play_sound(app: &App, slot: &str) {
    if app.sounds.play(slot) {
        println!("[sayit] sound: {slot}");
    } else if slot == "accept" {
        println!("[sayit] sound: accept (voice disabled)");
    }
}

/// One take's text plus where every one of its milliseconds went. gap.rs
/// merges this with the coordinator's clocks and the inject timing.
#[derive(Debug, Default)]
struct Take {
    text: String,
    /// Length of the recorded audio itself — the denominator every other
    /// number should be read against.
    audio_ms: u64,
    /// capture::stop — release tail + mic teardown wait + resample.
    stop_ms: u64,
    engine_wait_ms: u64,
    attempts: u32,
    wav_ms: u64,
    http_ms: u64,
    parse_ms: u64,
    /// Dictionary pass, in MICROseconds — logged to prove it stays free.
    dict_us: u64,
}

async fn stop_and_transcribe(app: &App, key_up_ms: u64) -> Result<Take, String> {
    let t = std::time::Instant::now();
    // key_up_ms is the OS stamp: if speech ran into the release, the stop
    // keeps listening until the word ends (capture/tail.rs).
    let samples = capture::stop(&app.capture, key_up_ms)?;
    let stop_ms = t.elapsed().as_millis() as u64;
    let audio_ms = samples.len() as u64 * 1000 / capture::TARGET_SAMPLE_RATE as u64;
    println!(
        "[sayit] captured {:.1}s of audio",
        samples.len() as f32 / capture::TARGET_SAMPLE_RATE as f32
    );
    // Silence filter, layer 1 (silence.rs): a take with no voice in it
    // stops here, before the engine — asleep or awake — is ever asked.
    // Empty text is the coordinator's existing "heard nothing" path; every
    // engine number stays at its default zero, because none of it ran.
    if silence::is_silent(&samples) {
        return Ok(Take {
            audio_ms,
            stop_ms,
            ..Take::default()
        });
    }
    // On Whisper, the dictionary's spellings ride along as its prompt, so
    // names come out right the first time; the same vocabulary then checks
    // the answer for an echo. Nano reads no prompt: its vocabulary stays
    // empty, so there's no prompt and nothing to echo, and the dictionary
    // corrects after the fact (below). (The lock drops at the end of this
    // statement — never held across the .await below.)
    let engine = sidecar::engine();
    let vocab = if engine.takes_prompt() {
        dictionary::vocabulary(&app.rules.0.lock().unwrap())
    } else {
        Vec::new()
    };
    let prompt = dictionary::prompt(&vocab);
    // Patient: if the take raced an engine wake, wait for it. 90s covers
    // even a first-ever CUDA warmup.
    let (text, timing) =
        transcribe::transcribe_waiting(samples, engine, prompt, std::time::Duration::from_secs(90))
            .await?;
    println!("[sayit] transcribed: {text:?}");
    // Silence filter, layer 3 (credits.rs): drop a subtitle credit the
    // model tacked on ("Thanks for watching!") — only ever at the very end.
    let text = credits::strip(&text).to_owned();
    // Near-silence can make Whisper read the prompt back ("Khalid, sayit,
    // Tauri"). That's the engine, not you: down the "heard nothing" path.
    // (With no prompt sent, the vocabulary is empty and this never fires.)
    let text = if dictionary::is_prompt_echo(&vocab, &text) {
        println!("[sayit] dictionary: dropped a prompt echo");
        String::new()
    } else {
        text
    };
    // The dictionary pass: fix the model's known mishearings before anyone
    // downstream sees the text. In-memory rules, microsecond cost.
    let t = std::time::Instant::now();
    let corrected = dictionary::apply(&app.rules.0.lock().unwrap(), &text);
    let dict_us = t.elapsed().as_micros() as u64;
    if corrected != text {
        println!("[sayit] dictionary: {corrected:?}");
    }
    println!(
        "[timing] stop_and_transcribe: stop {stop_ms}ms · wait {}ms · wav {}ms · inference {}ms · \
         parse {}ms · dict {dict_us}µs — for {:.1}s of audio",
        timing.engine_wait_ms,
        timing.wav_ms,
        timing.http_ms,
        timing.parse_ms,
        audio_ms as f32 / 1000.0
    );
    Ok(Take {
        text: corrected,
        audio_ms,
        stop_ms,
        engine_wait_ms: timing.engine_wait_ms,
        attempts: timing.attempts,
        wav_ms: timing.wav_ms,
        http_ms: timing.http_ms,
        parse_ms: timing.parse_ms,
        dict_us,
    })
}
