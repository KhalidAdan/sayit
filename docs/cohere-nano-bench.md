# Cohere Transcribe 2 Nano vs Whisper small, measured on this PC

*Run on 2026-12-07, the day Cohere released Transcribe 2.0, on the RTX 2070 +
i7-8700 (driver 610.88). Question: should sayit's engine move from Whisper
small to Nano?*

## Verdict

**Yes, on speed.** Timed the way real dictation runs (the GPU sits idle while
you talk), Nano cuts the engine's share of the gap by about a third: median
**287 ms vs 415 ms**, p90 435 vs 610, worst 601 vs 924. It also starts in
about 1.3 s instead of 4.7 s, which is the wait after an idle-sleep wake,
and holds less GPU memory.

Accuracy was a tie on these clips, with one known loss: Nano can't take
sayit's dictionary words as hints, and it misspelled a Warhammer name that
Whisper got right because of the hint.

## Setup

| | Whisper small (today) | Nano (candidate) |
|---|---|---|
| Engine | `whisper-server` 1.9.1, CUDA 12.4 | CrispASR 0.8.57 `crispasr --server`, CUDA 13 build |
| Model | `ggml-small.bin`, 465 MB | `cohere-transcribe-2-nano-q8_0.gguf`, 504 MB |
| Request | `file`, `response_format=json`, `prompt` = the dictionary words (what sayit sends) | `file`, `response_format=json`, `language=en` |
| Flags | `-m … --host … --port …` (as `sidecar.rs`) | `-m … -l en -nt`, env `CRISPASR_COHERE_V2_GRAPH_CACHE=1` |

Checksums matched what the publishers list:

- `crispasr-windows-x86_64-cuda13.zip`: `9f9f1519…625e844c` (GitHub release digest)
- the GGUF: `190d17c4…cc4e9037` (Hugging Face LFS oid)

Both engines answer the same `POST /inference` with a `file` field and
return `{"text": …}`, so `transcribe.rs` talks to either one unchanged,
apart from the form fields.

**Clips** (21, 2.5–19 s, all 16 kHz mono like a real take):

- 12 Windows TTS sentences (voices David and Zira): short, medium and long
  ones, plus three that use the dictionary names (Kor'sarro Khan, Suboden
  Khan, Jev, Aeldari).
- JFK's "ask not" recording (real voice, old microphone).
- sayit's own `sidecar/test-utterance.wav`.
- Four clips with fan noise at 10 dB signal-to-noise.
- Three with no speech at all: fan, hiss, and a quiet room.

## Results

### Speed, with the GPU idle while "talking" (the number that matters)

Before each request the script waits as long as the clip lasts, so the GPU
drops its clocks just as it does while you hold the key. Whisper's median
here (415 ms) matches gap-log.csv's `http_ms` median over 1,763 real takes
(420 ms), so this method reproduces real life.

| Clip | Length | Whisper small | Nano |
|---|---|---|---|
| short-1 | 2.6 s | 323 ms | 134 ms |
| short-2 | 2.7 s | 336 | 197 |
| short-3 | 2.5 s | 291 | 175 |
| med-1 | 5.6 s | 420 | 307 |
| med-2 | 5.3 s | 342 | 313 |
| med-3 | 5.7 s | 466 | 232 |
| med-4 | 5.5 s | 387 | 289 |
| vocab-1 | 4.3 s | 428 | 249 |
| real-jfk | 11.0 s | 501 | 319 |
| noisy-med-1 | 5.6 s | 393 | 252 |
| long-1 | 15.7 s | 581 | 336 |
| long-2 | 18.9 s | 770 | 502 |
| **all, 4 rounds** | | **median 415, p90 610, max 924** | **median 287, p90 435, max 601** |

Back to back, with the GPU at full clocks, the two are much closer: Whisper
95 / 160 / 526 ms on short / medium / 19 s clips, tuned Nano 121 / 150 /
269. Whisper suffers more from a sleepy GPU.

### Accuracy (323 scored words, after sayit's dictionary)

| | Wrong words | Where |
|---|---|---|
| Whisper small | 8 (2.5%) | "weight" for "wait" (×2); the hint split "raiders" into "Ra iders" (×2); "jet bikes" |
| Nano | 6 (1.9%) | "Elderi" (×3) and "elderly" for **Aeldari**; "jet bikes" |

- Outside the made-up names and "jetbikes", Nano made no errors.
- Whisper spelled Aeldari right every time, because the dictionary hint
  told it the spelling.
- The dictionary rule `Eldari → Aeldari` doesn't catch Nano's "Elderi".
- CrispASR's `hotwords` option had no effect on Nano: same words, same
  speed.
- **Robot voices are too clean to separate the two on accuracy.** This run
  neither confirms nor refutes the leaderboard (Nano 5.77% WER vs Whisper
  large-v3 8.24%). That takes your own voice.

### Silence and noise

Neither engine typed anything on the fan, hiss or quiet-room clips.
Whisper's output only came out empty after `strip_markers`.

### Startup and memory

| | Launch to first answer | GPU memory |
|---|---|---|
| Whisper small | 4.7 s | +819 MiB |
| Nano | 1.2–1.5 s | +646 MiB |

## Tuning Nano

The defaults on CUDA weren't the fastest; the author only measured Metal,
CPU and a T4. Two settings help and change no words:

- `CRISPASR_COHERE_V2_GRAPH_CACHE=1` reuses the decoder graph between
  tokens: 19 s clip 474 → 339 ms.
- `-nt` skips the word-timestamp heads, which sayit never uses: 339 →
  269 ms.

Tried with no gain, or slower: `KSTEP` 4/8, `STEP_CACHE`, decoder
`FLASH`, `ENC_FLASH` + `FUSED_GLU`, `GQA_BROADCAST` + `CROSS_F16`, and
`-t 8` / `-t 12`.

Where a 5.6 s take's time goes (`CRISPASR_COHERE_V2_BENCH=1`):

- mel spectrogram 37–42 ms, on the CPU and single-threaded (about 7 ms per
  second of audio; `-t` doesn't change it)
- encoder ~60 ms
- decode ~1.3 ms per token

The mel step is the next big piece, and it's a fix for upstream.

## What a swap costs

- **`sidecar.rs`:** new exe, flags and env var; reap `crispasr.exe` by image
  path; the job object is unchanged.
- **`transcribe.rs`:** send `language=en` instead of `prompt`. The
  prompt-echo check becomes dead code.
- **Dictionary:** add `Elderi → Aeldari`. "elderly" can't safely be a rule.
- **VAD:** CrispASR has its own `vad` request field. Whisper's `--vad`
  flags don't carry over.
- **Linux:** `engine-linux.yml` builds `whisper-server`. CrispASR ships a
  Linux CUDA tarball, which would need the same signed-manifest treatment.
- **Disk:** the Windows CUDA folder is about 770 MB unpacked, about the
  same as `whisper-cublas`.

## Rerun it

The scripts are in `.build-tmp/cohere-bench/scripts`, which is gitignored:

- `make-tts.ps1` and `make-noise.py` build the clips.
- `start-engine.ps1` launches an engine and times its startup.
- `bench.mjs` measures accuracy and back-to-back speed.
- `paced.mjs` measures real-use speed.
- `tune*.ps1` try the speed settings.

Engines ran on ports 8650/8651/8652, never sayit's 8642, and were stopped
afterwards. GPU memory returned to its starting level.
