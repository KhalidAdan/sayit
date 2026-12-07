//! Which speech engine sits behind the HTTP wall, and the handful of facts
//! that differ between engines. Everything else is the same for all of them:
//! the WAV, the POST to `/inference`, the `{"text": …}` answer, the sleep and
//! wake, the crash-tie. That is why swapping the model never touched the rest
//! of the pipeline.
//!
//! - **Nano**: Cohere Transcribe 2 Nano (450M parameters, Apache 2.0) on
//!   CrispASR's server, a fork of whisper.cpp. On the RTX 2070 its share of
//!   the gap is a third smaller than Whisper's (median 287 vs 415 ms), it
//!   starts in about 1.3 s instead of 4.7, and it holds less VRAM
//!   (docs/cohere-nano-bench.md). It reads no prompt, so the dictionary
//!   corrects its spelling only after the fact.
//! - **Whisper**: whisper.cpp's `whisper-server` running Whisper small,
//!   sayit's engine from v1 through v0.6, and the fallback on both OSes:
//!   it runs whenever Nano's files aren't both in place (on Linux, until
//!   the background fetch has verified them, and always on a machine whose
//!   GPU can't run Nano's CUDA build).
//!
//! Each platform lists the engines it can run, best first
//! (`Platform::engines`), and sayit runs the first one whose program and
//! model are both on disk (`choose`).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    Nano,
    Whisper,
}

impl Engine {
    /// For logs and diagnostics.
    pub fn name(self) -> &'static str {
        match self {
            Engine::Nano => "Nano",
            Engine::Whisper => "Whisper small",
        }
    }

    /// The variable that points sayit at this engine's program, ahead of
    /// any search. Each engine has its own, so one machine can keep both
    /// set: falling back to Whisper, or reinstalling an older sayit, never
    /// hands one engine the other's program.
    pub fn sidecar_env(self) -> &'static str {
        match self {
            Engine::Nano => "SAYIT_NANO_SIDECAR",
            Engine::Whisper => "SAYIT_SIDECAR",
        }
    }

    /// Same, for the model file.
    pub fn model_env(self) -> &'static str {
        match self {
            Engine::Nano => "SAYIT_NANO_MODEL",
            Engine::Whisper => "SAYIT_MODEL",
        }
    }

    /// The model's file name, looked for under `models/` (paths.rs).
    pub fn model_file(self) -> &'static str {
        match self {
            // 8-bit weights: half the 919 MB original, and in CrispASR's
            // parity check 55 of 58 transcripts match Cohere's own exactly.
            Engine::Nano => "cohere-transcribe-2-nano-q8_0.gguf",
            Engine::Whisper => "ggml-small.bin",
        }
    }

    /// The engine's command line after the program name. Whisper's is
    /// exactly what sayit has always run (the VAD flags are added
    /// separately, in sidecar.rs).
    pub fn args(self, model: &Path, port: u16) -> Vec<OsString> {
        let mut args: Vec<OsString> = Vec::new();
        if self == Engine::Nano {
            args.push("--server".into());
        }
        args.extend([
            "-m".into(),
            model.as_os_str().to_owned(),
            "--host".into(),
            "127.0.0.1".into(),
            "--port".into(),
            port.to_string().into(),
        ]);
        if self == Engine::Nano {
            // English only, said up front: skips language detection (which
            // gets worse under 3 s of speech, and would otherwise download
            // a second model on first use), and keeps every take local.
            args.extend(["-l".into(), "en".into()]);
            // No word timestamps. The model can time every word; sayit
            // never asks when a word was said. Skipping it saved 20 ms on a
            // 5.6 s take and 70 ms on a 19 s one.
            args.push("-nt".into());
        }
        args
    }

    /// Environment for the engine process.
    pub fn env(self) -> &'static [(&'static str, &'static str)] {
        match self {
            // Reuse the decoder's compute graph from one token to the next
            // instead of rebuilding it every step: same words, a 19 s take
            // 474 → 339 ms on the RTX 2070. CrispASR leaves it off on CUDA
            // only because its author hadn't measured it there.
            Engine::Nano => &[("CRISPASR_COHERE_V2_GRAPH_CACHE", "1")],
            Engine::Whisper => &[],
        }
    }

    /// Does the decoder read a prompt (the dictionary's spellings, read to
    /// it before the audio)? Whisper does. Nano's only controls are the
    /// language and verbatim/clean, so it gets no prompt and no echo check.
    pub fn takes_prompt(self) -> bool {
        self == Engine::Whisper
    }

    /// Form fields sent with every take, besides the audio and any prompt.
    pub fn request_fields(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Engine::Nano => &[("response_format", "json"), ("language", "en")],
            Engine::Whisper => &[("response_format", "json")],
        }
    }

    /// Extra fields for the warmup's silent request only. Whisper's VAD
    /// must be off for it, or the silence would warm nothing (sidecar.rs).
    pub fn warmup_fields(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Engine::Nano => &[],
            Engine::Whisper => &[("vad", "false")],
        }
    }

    /// Whether whisper-server's Silero VAD flags apply. Nano runs without
    /// a VAD: on fan noise, hiss and a quiet room it typed nothing at all.
    pub fn has_vad(self) -> bool {
        self == Engine::Whisper
    }
}

/// The engine sayit will run, and where its two files are.
#[derive(Debug, PartialEq, Eq)]
pub struct Found {
    pub engine: Engine,
    pub exe: PathBuf,
    pub model: PathBuf,
    /// Why each better engine was passed over, one line apiece.
    pub passed_over: Vec<String>,
}

/// Run the first engine in `preferred` that `locate` finds (program and
/// model, both on disk). Pure: the search is passed in, so the tests can
/// ask it directly.
pub fn choose(
    preferred: &[Engine],
    locate: impl Fn(Engine) -> Result<(PathBuf, PathBuf), String>,
) -> Result<Found, String> {
    let mut passed_over = Vec::new();
    for &engine in preferred {
        match locate(engine) {
            Ok((exe, model)) => {
                return Ok(Found {
                    engine,
                    exe,
                    model,
                    passed_over,
                })
            }
            Err(why) => passed_over.push(format!("{}: {why}", engine.name())),
        }
    }
    Err(format!("no engine found — {}", passed_over.join("; ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(engine: Engine) -> (PathBuf, PathBuf) {
        (
            PathBuf::from(format!("{}.exe", engine.name())),
            PathBuf::from(engine.model_file()),
        )
    }

    #[test]
    fn the_first_engine_found_runs() {
        let found = choose(&[Engine::Nano, Engine::Whisper], |e| Ok(files(e))).unwrap();
        assert_eq!(found.engine, Engine::Nano);
        assert!(found.passed_over.is_empty());
    }

    #[test]
    fn a_missing_engine_falls_back_and_says_why() {
        let found = choose(&[Engine::Nano, Engine::Whisper], |e| match e {
            Engine::Nano => Err("crispasr.exe not found".into()),
            Engine::Whisper => Ok(files(e)),
        })
        .unwrap();
        assert_eq!(found.engine, Engine::Whisper);
        assert_eq!(found.passed_over, vec!["Nano: crispasr.exe not found"]);
    }

    #[test]
    fn nothing_found_names_every_engine_tried() {
        let why = choose(&[Engine::Nano, Engine::Whisper], |e| {
            Err(format!("{} missing", e.model_file()))
        })
        .unwrap_err();
        assert!(
            why.contains("Nano: cohere-transcribe-2-nano-q8_0.gguf missing"),
            "{why}"
        );
        assert!(
            why.contains("Whisper small: ggml-small.bin missing"),
            "{why}"
        );
    }

    #[test]
    fn whisper_runs_with_exactly_the_command_line_it_always_had() {
        let args = Engine::Whisper.args(Path::new("models/ggml-small.bin"), 8642);
        assert_eq!(
            args,
            [
                "-m",
                "models/ggml-small.bin",
                "--host",
                "127.0.0.1",
                "--port",
                "8642"
            ]
            .map(OsString::from)
        );
        assert!(Engine::Whisper.env().is_empty());
    }

    #[test]
    fn nano_runs_as_a_server_in_english_without_word_timestamps() {
        let args = Engine::Nano.args(Path::new("m.gguf"), 8642);
        let args: Vec<&str> = args.iter().map(|a| a.to_str().unwrap()).collect();
        assert_eq!(args[0], "--server");
        assert!(args.windows(2).any(|w| w == ["-m", "m.gguf"]));
        assert!(args.windows(2).any(|w| w == ["--port", "8642"]));
        assert!(args.windows(2).any(|w| w == ["-l", "en"]));
        assert!(args.contains(&"-nt"));
        assert_eq!(
            Engine::Nano.env(),
            &[("CRISPASR_COHERE_V2_GRAPH_CACHE", "1")]
        );
    }

    #[test]
    fn only_whisper_reads_the_dictionary_as_a_prompt() {
        assert!(Engine::Whisper.takes_prompt());
        assert!(!Engine::Nano.takes_prompt());
    }

    #[test]
    fn every_request_asks_for_json_and_nano_is_told_the_language() {
        for engine in [Engine::Nano, Engine::Whisper] {
            assert!(engine
                .request_fields()
                .contains(&("response_format", "json")));
        }
        assert!(Engine::Nano.request_fields().contains(&("language", "en")));
    }

    #[test]
    fn each_engine_has_its_own_override_variables() {
        assert_ne!(Engine::Nano.sidecar_env(), Engine::Whisper.sidecar_env());
        assert_ne!(Engine::Nano.model_env(), Engine::Whisper.model_env());
        // Whisper keeps the names existing installs already set.
        assert_eq!(Engine::Whisper.sidecar_env(), "SAYIT_SIDECAR");
        assert_eq!(Engine::Whisper.model_env(), "SAYIT_MODEL");
    }
}
