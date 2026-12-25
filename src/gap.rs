//! The gap, measured, not vibed: release-to-text-landed per take, split
//! across every stage. One breakdown in the log, one row in gap-log.csv in
//! the app config dir (next to settings.json — it's this machine's diary),
//! so tuning has a dataset.

use crate::inject::InjectTiming;
use crate::Take;
use std::io::{BufRead, Write};

/// Wall-clock stamps the coordinator collects as a take moves through it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stamps {
    /// The OS key-up event: the take's true zero.
    pub key_up: u64,
    /// The coordinator picked the release up.
    pub entered: u64,
    /// stop_and_transcribe began, and its answer arrived.
    pub transcribe_called: u64,
    pub transcribed: u64,
    /// The paste began, and its answer arrived.
    pub inject_called: u64,
    pub injected: u64,
}

/// One take's full timing breakdown. All milliseconds except dict_us (in
/// `take`). Signed: two clocks are subtracted, so rounding may make -1.
#[derive(Debug)]
pub struct Gap {
    /// Key-up → inject returned. The number the old log recorded.
    total_ms: i64,
    /// Key-up → text visible on screen, so before inject's clipboard
    /// restore. THIS is the gap the north star talks about.
    pub felt_ms: i64,
    /// Key-up OS event → the coordinator has it.
    dispatch_ms: i64,
    /// Coordinator housekeeping around the two pipeline stages: the trigger
    /// and tray updates. (The pill is never waited for.)
    pre_ms: i64,
    /// The two stages' round trips, minus the work they account for.
    ipc_ms: i64,
    take: Take,
    inject: InjectTiming,
}

fn between(earlier: u64, later: u64) -> i64 {
    later as i64 - earlier as i64
}

impl Gap {
    pub fn new(at: Stamps, take: Take, inject: InjectTiming) -> Self {
        let total_ms = between(at.key_up, at.injected);
        let accounted =
            take.stop_ms + take.engine_wait_ms + take.wav_ms + take.http_ms + take.parse_ms;
        let transcribe_trip = between(at.transcribe_called, at.transcribed);
        let inject_trip = between(at.inject_called, at.injected);
        Self {
            total_ms,
            felt_ms: total_ms - (inject.total_ms as i64 - inject.visible_ms as i64),
            dispatch_ms: between(at.key_up, at.entered),
            pre_ms: between(at.entered, at.transcribe_called)
                + between(at.transcribed, at.inject_called),
            ipc_ms: (transcribe_trip - accounted as i64).max(0)
                + (inject_trip - inject.total_ms as i64).max(0),
            take,
            inject,
        }
    }

    pub fn log(&self) {
        self.print();
        self.append_to_csv();
    }

    fn print(&self) {
        let (take, inject) = (&self.take, &self.inject);
        let chars = take.text.chars().count();
        println!(
            "[gap] ━━ felt {}ms · total {}ms · {:.1}s audio · {chars} chars",
            self.felt_ms,
            self.total_ms,
            take.audio_ms as f32 / 1000.0
        );
        let row = |label: &str, ms: i64, note: &str| {
            let pct = (ms as f32 / self.felt_ms as f32 * 100.0).round();
            println!("[gap]   {label:<13}{ms:>6}ms {pct:>3}%  {note}");
        };
        let plural = if take.attempts == 1 { "" } else { "s" };
        row("dispatch", self.dispatch_ms, "key-up event → coordinator");
        row("housekeeping", self.pre_ms, "trigger + tray");
        row(
            "mic stop",
            take.stop_ms as i64,
            "tail + teardown + resample",
        );
        row(
            "engine wait",
            take.engine_wait_ms as i64,
            &format!("{} attempt{plural}", take.attempts),
        );
        row("wav encode", take.wav_ms as i64, "");
        row("inference", take.http_ms as i64, "engine, http round-trip");
        row("parse", take.parse_ms as i64, "");
        row(
            "dictionary",
            (take.dict_us as f32 / 1000.0).round() as i64,
            &format!("({}µs)", take.dict_us),
        );
        row("thread hops", self.ipc_ms, "to both stages and back");
        row(
            "inject",
            inject.visible_ms as i64,
            "clipboard + settle + ctrl-v → VISIBLE",
        );
        println!(
            "[gap]   (+{}ms clipboard restore after the text landed — excluded from felt)",
            inject.total_ms - inject.visible_ms
        );
        println!(
            "[sayit] gap: felt {}ms (total {}ms) for {chars} chars",
            self.felt_ms, self.total_ms
        );
    }

    /// A pre-breakdown log file (three columns) is shelved aside as
    /// gap-log-v1.csv rather than mixed into the new schema.
    fn append_to_csv(&self) {
        let Some(dir) = crate::paths::config_dir() else {
            return;
        };
        let _ = std::fs::create_dir_all(&dir);
        let csv = dir.join("gap-log.csv");
        let stamp = crate::hotkey::now_ms() / 1000;

        // Schema check: an existing file whose header isn't ours gets renamed,
        // not appended to — mixed-width rows would poison the dataset.
        if let Ok(existing) = std::fs::File::open(&csv) {
            let first = std::io::BufReader::new(existing)
                .lines()
                .next()
                .and_then(|l| l.ok())
                .unwrap_or_default();
            if first.trim() != HEADER {
                let mut shelf = dir.join("gap-log-v1.csv");
                if shelf.exists() {
                    shelf = dir.join(format!("gap-log-v1-{stamp}.csv"));
                }
                match std::fs::rename(&csv, &shelf) {
                    Ok(()) => {
                        println!("[sayit] gap-log: old schema shelved as {}", shelf.display())
                    }
                    Err(e) => {
                        // Never risk a poisoned dataset: better to drop one row
                        // than append 16 columns under a 3-column header.
                        eprintln!("[sayit] gap-log: can't shelve old log ({e}); skipping this row");
                        return;
                    }
                }
            }
        }

        let new = !csv.exists();
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(csv)
        {
            if new {
                let _ = writeln!(file, "{HEADER}");
            }
            let _ = writeln!(file, "{stamp},{}", self.row());
        }
    }

    fn row(&self) -> String {
        let (take, inject) = (&self.take, &self.inject);
        format!(
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            self.total_ms,
            self.felt_ms,
            take.text.chars().count(),
            take.audio_ms,
            self.dispatch_ms,
            self.pre_ms,
            take.stop_ms,
            take.engine_wait_ms,
            take.wav_ms,
            take.http_ms,
            take.parse_ms,
            take.dict_us,
            self.ipc_ms,
            inject.visible_ms,
            inject.total_ms
        )
    }
}

/// `ipc_ms` dates from when two processes shared this work. The name stays:
/// a new header would shelve every row this machine has collected.
const HEADER: &str = "unix_ts,total_ms,felt_ms,chars,audio_ms,dispatch_ms,pre_ms,stop_ms,\
engine_wait_ms,wav_ms,http_ms,parse_ms,dict_us,ipc_ms,inject_visible_ms,inject_total_ms";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_millisecond_lands_in_its_column() {
        let at = Stamps {
            key_up: 1_000,
            entered: 1_003,
            transcribe_called: 1_005,
            transcribed: 1_300,
            inject_called: 1_301,
            injected: 1_700,
        };
        let take = Take {
            text: "hello".into(),
            audio_ms: 2_000,
            stop_ms: 40,
            engine_wait_ms: 1,
            attempts: 1,
            wav_ms: 2,
            http_ms: 240,
            parse_ms: 3,
            dict_us: 12,
        };
        let inject = InjectTiming {
            visible_ms: 80,
            total_ms: 390,
        };
        let gap = Gap::new(at, take, inject);
        // 700ms in all; the last 310 are the clipboard restore nobody feels.
        assert_eq!(gap.felt_ms, 390);
        assert_eq!(gap.row(), "700,390,5,2000,3,3,40,1,2,240,3,12,18,80,390");
        assert_eq!(gap.row().split(',').count() + 1, HEADER.split(',').count());
    }
}
