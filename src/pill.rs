//! The pill's contract: what the waveform overlay can say, for how long,
//! and in which words. The coordinator decides WHEN the pill changes,
//! ui/pill.rs decides how each state LOOKS, and this is the one place they
//! agree, and the one place the copy lives.
//!
//! Pure on purpose: no OS, no drawing. The tests at the bottom are the spec.

use std::time::Duration;

/// Every word the coordinator can send the pill. These say what the
/// PIPELINE is doing; ui/pill.rs turns them into what the pill SHOWS, and
/// the two can differ for a moment, because the mic is the truth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Word {
    Hidden,
    Recording,
    /// The key is up and the take is being transcribed. The mic may still
    /// be open (a release tail keeps it listening past key-up), so the pill
    /// keeps the recording bars for as long as mic levels keep arriving,
    /// and shows the thinking light once they stop.
    Thinking,
    /// Transcription returned, so the mic is certainly closed: the thinking
    /// light, whatever the levels did. (The look is the same for
    /// transcribing and injecting: to the user it's one wait.)
    Typing,
    Over(Verdict),
}

/// How a take ended — the pill's last word before it hides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Done,
    HeardNothing,
    Failed(Reason),
}

/// Capture reports a mic level every 50ms, silence included, for exactly
/// as long as the mic is open. Three missed ticks means it closed.
pub const MIC_QUIET: Duration = Duration::from_millis(150);
/// The thinking light stays up at least this long before a verdict replaces
/// it, so a fast take still registers as "it worked on that" instead of a
/// flicker. Held by the pill, which alone knows when the light came on.
pub const THINKING_MIN: Duration = Duration::from_millis(200);
/// Every verdict fades out over the last FADE of its life.
pub const FADE: Duration = Duration::from_millis(160);
/// After a verdict's life, the coordinator waits this much longer before
/// hiding the window, so the faded-out (empty) frame is the one on screen
/// when it goes — and the one a later show briefly re-shows.
const SETTLE: Duration = Duration::from_millis(60);

pub const HEARD_NOTHING: &str = "heard nothing — mic muted?";

impl Verdict {
    /// Each verdict's visible life. Its exit fade ends exactly here.
    pub fn life(self) -> Duration {
        Duration::from_millis(match self {
            Self::Done => 300,
            Self::HeardNothing => 2000,
            Self::Failed(_) => 5000,
        })
    }

    /// When the coordinator hides the window, counted from the moment it
    /// sends the verdict: the pill may first hold the thinking light, then
    /// the verdict lives its life, then the empty frame settles.
    pub fn hide_after(self) -> Duration {
        THINKING_MIN + self.life() + SETTLE
    }

    /// The one-line message, for the verdicts that have one.
    pub fn note(self) -> Option<&'static str> {
        match self {
            Self::Done => None,
            Self::HeardNothing => Some(HEARD_NOTHING),
            Self::Failed(reason) => Some(reason.sentence()),
        }
    }
}

// ---- why a take failed, in plain words --------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    NoMic,
    MicWontStart,
    MicNoAudio,
    EngineSilent,
    EngineError,
    PasteFailed,
    PasteStuck,
    Unknown,
}

impl Reason {
    /// One short sentence per cause. Lowercase and unpunctuated like every
    /// other tray line, because each one also appears there as
    /// "ready — last take failed: <reason>". No codes, no paths — the raw
    /// error stays in the log, next to the reason it was mapped to.
    pub fn sentence(self) -> &'static str {
        match self {
            Self::NoMic => "no mic found",
            Self::MicWontStart => "the mic won't start",
            Self::MicNoAudio => "the mic sent no audio",
            Self::EngineSilent => "the engine didn't answer",
            Self::EngineError => "the engine hit an error",
            Self::PasteFailed => "couldn't paste the text",
            // A paste that never returned may or may not have landed first.
            Self::PasteStuck => "the paste got stuck",
            Self::Unknown => "something went wrong",
        }
    }
}

/// What the coordinator knows when a take fails: a stage that answered with
/// an error, or a stage that never answered at all.
#[derive(Clone, Copy, Debug)]
pub enum Failure<'a> {
    Capture(&'a str),
    Transcribe(&'a str),
    #[allow(dead_code)] // The text is only for the log.
    Inject(&'a str),
    TranscribeTimeout,
    InjectTimeout,
}

/// Which sentence a failure deserves. Matching on error text is positive
/// identification only: a message this function doesn't recognise becomes
/// Unknown — an honest shrug — never a confident wrong reason. The texts
/// matched live in capture.rs (start, stop) and transcribe.rs.
pub fn reason_for(failure: Failure) -> Reason {
    match failure {
        // Everything capture can say is the mic refusing to start; only a
        // missing device gets its own, more useful, sentence.
        Failure::Capture(text) if text.contains("no microphone found") => Reason::NoMic,
        Failure::Capture(_) => Reason::MicWontStart,
        Failure::Transcribe(text) => {
            if text.contains("before the microphone delivered audio") {
                Reason::MicNoAudio
            } else if text.starts_with("engine never answered") {
                Reason::EngineSilent
            } else if text.starts_with("sidecar returned") {
                Reason::EngineError
            } else {
                Reason::Unknown
            }
        }
        Failure::Inject(_) => Reason::PasteFailed,
        // The stage that was running when time ran out is the one that hung.
        Failure::TranscribeTimeout => Reason::EngineSilent,
        Failure::InjectTimeout => Reason::PasteStuck,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REASONS: [Reason; 8] = [
        Reason::NoMic,
        Reason::MicWontStart,
        Reason::MicNoAudio,
        Reason::EngineSilent,
        Reason::EngineError,
        Reason::PasteFailed,
        Reason::PasteStuck,
        Reason::Unknown,
    ];
    const VERDICTS: [Verdict; 3] = [
        Verdict::Done,
        Verdict::HeardNothing,
        Verdict::Failed(Reason::Unknown),
    ];

    /// Cause by cause; the error texts are copied from the Rust that says them.
    #[test]
    fn every_failure_gets_its_own_reason() {
        for (failure, want) in [
            (Failure::Capture("no microphone found"), Reason::NoMic),
            (
                Failure::Capture("microphone did not start (device hung after replug?)"),
                Reason::MicWontStart,
            ),
            (
                Failure::Capture(
                    "mic stream won't start: The requested device is no longer available.",
                ),
                Reason::MicWontStart,
            ),
            (
                Failure::Transcribe(
                    "recording ended before the microphone delivered audio (12/2400 samples)",
                ),
                Reason::MicNoAudio,
            ),
            (
                Failure::Transcribe(
                    "engine never answered: sidecar unreachable: error sending request",
                ),
                Reason::EngineSilent,
            ),
            (
                Failure::Transcribe(
                    "sidecar returned 500 Internal Server Error: failed to read audio",
                ),
                Reason::EngineError,
            ),
            // An error nobody taught us is an honest shrug.
            (
                Failure::Transcribe("expected value at line 1 column 1"),
                Reason::Unknown,
            ),
            (
                Failure::Inject("Linux input worker did not answer"),
                Reason::PasteFailed,
            ),
            (Failure::TranscribeTimeout, Reason::EngineSilent),
            // It may have landed before it hung, so the pill can't claim it failed.
            (Failure::InjectTimeout, Reason::PasteStuck),
        ] {
            assert_eq!(reason_for(failure), want, "{failure:?}");
        }
    }

    #[test]
    fn the_copy_fits_the_pill_and_says_nothing_it_shouldnt() {
        // HEARD_NOTHING is the longest line the pill was checked with on
        // screen at 280px wide.
        let longest = HEARD_NOTHING.chars().count();
        for reason in REASONS {
            let sentence = reason.sentence();
            assert!(
                sentence.chars().count() <= longest,
                "{sentence:?} is too long"
            );
            assert!(
                !sentence.contains(|c: char| c.is_ascii_digit() || "/\\:".contains(c)),
                "{sentence:?} has a code or a path"
            );
        }
    }

    #[test]
    fn a_failure_never_echoes_the_raw_error() {
        let raw = "failed to open mic stream: C:\\Users\\k\\x.dll 0x80070005";
        let verdict = Verdict::Failed(reason_for(Failure::Capture(raw)));
        assert_eq!(verdict.note(), Some("the mic won't start"));
    }

    #[test]
    fn verdicts_live_as_long_as_they_should() {
        assert!(Verdict::Done.life() <= Duration::from_millis(400));
        assert_eq!(Verdict::HeardNothing.life(), Duration::from_secs(2));
        let failed = Verdict::Failed(Reason::Unknown).life();
        assert!((Duration::from_secs(4)..=Duration::from_secs(6)).contains(&failed));
        for verdict in VERDICTS {
            assert!(verdict.life() > FADE, "{verdict:?} outlives its own fade");
            // The pill may hold the thinking light before a verdict; the
            // window must not go before the held verdict has faded out.
            assert!(verdict.hide_after() >= THINKING_MIN + verdict.life() + SETTLE);
        }
    }

    #[test]
    fn the_mic_counts_as_closed_after_three_missed_ticks() {
        assert!(MIC_QUIET >= Duration::from_millis(3 * 50));
    }
}
