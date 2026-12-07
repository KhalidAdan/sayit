# The Sidecar — proven on Windows and Linux

## Engine: Cohere Transcribe 2 Nano — Windows 2026-12-07, Linux next

From v0.7.0, sayit on Windows runs **Cohere Transcribe 2 Nano** (450M
parameters, Apache 2.0) on **CrispASR** v0.8.57, a whisper.cpp fork.
Whisper small is kept as the fallback. Why: on the RTX 2070 Nano's
median engine time is 287 ms against Whisper's 415 ms, with equal accuracy
on our clips. See [`cohere-nano-bench.md`](cohere-nano-bench.md) for the
bench, the checksums and the tuning. Linux runs Nano too, from its own
signed CUDA companion; see [Linux Nano](#linux-nano) below.

**What's installed on Windows** (both gitignored, fetched by hand like
Whisper's files):

- `sidecar/crispasr/crispasr-windows-x86_64-cuda13/crispasr.exe` and the DLLs
  beside it, unzipped from `crispasr-windows-x86_64-cuda13.zip` (CrispASR
  GitHub release v0.8.57). It logs a harmless "CUDA minor version mismatch"
  (built for 13.0, driver runtime 13.3).
- `models/cohere-transcribe-2-nano-q8_0.gguf`: 504 MB, Q8_0.

**How sayit picks an engine.** Each platform lists engines in order of
preference (`Platform::engines()`). On both Windows and Linux the order is
Nano, then Whisper. The first engine whose exe and model both exist runs.
Each file is looked for in this order: the engine's own environment
variable, then the managed folder, then repo-relative paths walking up from
`sayit.exe`. The log names the winner, and why any engine before it was
passed over. It says so at the first start, and again whenever a later
start (every wake from idle sleep is one) picks a different engine:

```
[sayit] engine: Nano (…\crispasr.exe, model …\cohere-transcribe-2-nano-q8_0.gguf)
```

| | Nano | Whisper |
|---|---|---|
| exe override | `SAYIT_NANO_SIDECAR` | `SAYIT_SIDECAR` |
| model override | `SAYIT_NANO_MODEL` | `SAYIT_MODEL` |

The variables are kept apart on purpose, so an old `SAYIT_SIDECAR` that
points at `whisper-server.exe` is never started with Nano's flags.
**To roll back** to Whisper without reinstalling, make Nano not found and
restart sayit. For the installed Windows app, that means removing the two
`SAYIT_NANO_*` variables. On Linux, set `SAYIT_NANO_MODEL` to a path that
doesn't exist (deleting the model works too, but the background fetch below
downloads it again).

**How it runs** (`engine.rs` holds every per-engine difference):

```
crispasr.exe --server -m models\cohere-transcribe-2-nano-q8_0.gguf --host 127.0.0.1 --port 8642 -l en -nt
```

with `CRISPASR_COHERE_V2_GRAPH_CACHE=1` in its environment.

- `-l en` skips language detection, which would otherwise download a second
  model on first use.
- `-nt` skips word timestamps, which sayit never reads.
- The graph cache reuses the decoder graph between tokens.

The request is the same `POST /inference` with a `file` field as before,
plus `language=en`, and it returns `{"text": …}`.

**What Nano gives up:**

- **No prompt.** The dictionary's spellings are no longer sent to the
  engine as hints, so a name the dictionary hasn't seen comes out spelled
  however Nano hears it. The fix is a dictionary rule; replacement after
  transcription works exactly as before. With no prompt sent,
  `is_prompt_echo` never fires.
- **No Silero VAD.** `"vad": true` is ignored with one log line. The
  energy gate and the credits filter still run.
- **English only, as configured.** Nano knows 14 languages; sayit pins
  English.

**Smoke, 2026-12-07** (release build, RTX 2070):

- The app spawned the engine with exactly the command line above, as a job
  object child. It logged "warm and ready in 3.4 s" on first boot.
- Real speech sent through the app's exact form fields came back word-perfect:
  - a 5.6 s clip, clean and noisy;
  - a stitched 40.2 s clip, which Nano splits into chunks internally,
    answered in 0.94 s.
- Killing sayit took `crispasr.exe` down with it.

## Linux Nano

On Linux, sayit downloads Nano into the managed folder
(`${XDG_DATA_HOME:-~/.local/share}/dev.khalid.sayit`) beside Whisper's
files, and runs it from there:

```
engine/whisper-server                          Whisper small's program (and whatever its archive ships)
engine/crispasr                                Nano's program
engine/crispasr.backend                        which build that is: cuda-12.4-sm86
models/ggml-small.bin
models/cohere-transcribe-2-nano-q8_0.gguf
```

```bash
~/.local/share/dev.khalid.sayit/engine/crispasr --server \
  -m ~/.local/share/dev.khalid.sayit/models/cohere-transcribe-2-nano-q8_0.gguf \
  --host 127.0.0.1 --port 8642 -l en -nt
```

with `CRISPASR_COHERE_V2_GRAPH_CACHE=1`, exactly as on Windows.

**The companion.** `.github/workflows/engine-linux.yml` (run by hand,
companion `crispasr`) builds CrispASR v0.8.57's `crispasr` in the same
`nvidia/cuda:12.4.1-devel-ubuntu22.04` container as `whisper-server`, for
SM 8.6, with `GGML_STATIC` linking the CUDA runtime and cuBLAS in. OpenMP is
off (ggml's and CrispASR's own), so nothing needs `libgomp`, and the CPU
code targets AVX2 rather than the build machine. Before anything is signed,
the job:

- fails unless `ldd` lists only the driver's `libcuda.so.1` and the C/C++
  runtime (`libc`, `libm`, `libdl`, `libpthread`, `librt`, `libstdc++`,
  `libgcc_s`, the loader);
- downloads the pinned model, checks its size and SHA-256, starts the server
  with sayit's command line (plus `-ng`, since the runner has no GPU) and
  requires the JFK sample's "ask not what your country can do for you".

It publishes `crispasr-cuda-linux-x86_64.tar.gz` (folder `crispasr-cuda/`:
the program, CrispASR's `LICENSE` and `THIRD_PARTY_NOTICES.txt`) and
`crispasr-linux-x86_64.json` with its `.sig`, signed with the updater key
exactly like `whisper-server`'s manifest, under the release tag
`engine-crispasr-v0.8.57-cuda12.4`.

**The download** (`platform/linux/assets.rs`):

- The manifest must verify against the updater key and name the
  `cuda-12.4-sm86` backend. The archive is checked against the manifest's
  size and SHA-256; `crispasr` is renamed into `engine/` without touching
  `whisper-server`, then the archive is deleted.
- The model comes from `cstr/cohere-transcribe-2.0-nano-GGUF` on Hugging
  Face, pinned to commit `9a191d6b`: 504,498,240 bytes, SHA-256
  `190d17c4cc5eb57cea55d4b8dae41ec1c033c6f7e8a7bd1efcd526d0cc4e9037` (the
  file's LFS oid, and the file benched on Windows).
- Both download to `.part` files that resume after an interruption, and each
  appears under its real name only after it verifies, so a half-fetched Nano
  is never chosen.
- There is no CPU build of the companion, and it carries kernels for SM 8.6
  only (newer GPUs compile its PTX). So Nano is fetched only where it can
  start: the NVIDIA driver loaded (`/proc/driver/nvidia/version`) and no GPU
  older than compute capability 8.6 by `nvidia-smi`. Anywhere else Whisper
  small runs, on its own CPU build if need be.

**When it downloads.**

- First-run setup fetches Whisper small, then Nano. Nano failing never fails
  setup: the machine finishes setup on Whisper.
- Machines that finished setup earlier never run setup again. At every
  launch, if Nano isn't found, sayit fetches it in the background while the
  engine it already has answers the key. Once both files verify, the next
  engine start (the next wake from idle sleep, or the next launch) runs
  Nano and the log says `engine: Nano`.
- A Whisper reinstall moves Nano's program across rather than deleting it.

**First build, 2026-12-07** (engine-linux.yml run 47922461487, 18 min):

- `ldd` listed only `libcuda.so.1`, `libstdc++`, `libm`, `libgcc_s`, `libc`,
  `libdl`, `libpthread`, `librt` and the loader.
- On the runner's CPU, the server took the JFK sample (11.0 s) and answered
  word-perfect in 0.51 s.
- The archive is 416,994,470 bytes. The published manifest verifies against
  the updater key with `assets.rs`'s own steps, and a tampered copy is
  refused.

**Not yet verified:** a live run on the RTX 3070. The checklist is in the
PR that added this (#18).

## Linux proof — 2026-08-02

`whisper-server` v1.9.1 is compiled in an NVIDIA CUDA 12.4 container for SM
8.6. It is one 653 MB executable with CUDA runtime and cuBLAS linked in; `ldd`
shows no CUDA toolkit or NCCL dependency, only the normal NVIDIA driver
`libcuda.so.1` and baseline system C/C++ libraries.

On this machine's RTX 3070, the server loaded `ggml-small.bin` and reported its
CUDA backend ready in 3 seconds. Two 0.5-second silence inference requests took
112 ms and 43 ms. The first-run setup performs the same inference as warmup.
Released apps select this engine through a signed companion manifest, with the
pinned official Ubuntu CPU archive as a functional fallback.

```bash
~/.local/share/dev.khalid.sayit/engine/whisper-server \
  -m ~/.local/share/dev.khalid.sayit/models/ggml-small.bin \
  --host 127.0.0.1 --port 8642
```

## Windows proof — 2026-07-25

Step 1 of v1 proved whisper.cpp's server on the RTX 2070 via CUDA. Numbers and
procedure remain below so nobody rediscovers this.

## What's installed

- `sidecar/whisper-cublas/Release/whisper-server.exe` — whisper.cpp **v1.9.1**, CUDA
  12.4 build (`whisper-cublas-12.4.0-bin-x64.zip` from the ggml-org/whisper.cpp GitHub
  release, 646 MB). Driver 595.97 / CUDA 13.2 runs it fine.
- `models/ggml-small.bin` — Whisper `small`, 465 MB, from the official
  ggerganov/whisper.cpp Hugging Face repo. Loads as 487 MB in VRAM.
- `models/ggml-silero-v5.1.2.bin` — Silero VAD for `--vad`, 885,098 bytes,
  SHA-256 `29940d98d42b91fbd05ce489f3ecf7c72f0a42f027e4875919a28fb4c04ea2cf`, from the
  official ggml-org/whisper-vad Hugging Face repo. **Opt-in, off by default**
  (it widens the gap — see design consequence 7). To turn it on: put the file
  beside `ggml-small.bin` (or point `SAYIT_VAD_MODEL` at it), set `"vad": true`
  in settings.json, and restart sayit. Opted in but the file is absent, or of any
  other size, the engine runs without VAD and logs why. Nothing downloads it, on
  either OS — fetch it by hand, the same way the model arrives on Windows.
- The same zip also ships `whisper-stream.exe`, VAD test tools, and Parakeet binaries —
  v3 material, already on disk.

## How to run it

```
sidecar\whisper-cublas\Release\whisper-server.exe -m models\ggml-small.bin --host 127.0.0.1 --port 8642
```

Transcribe: `POST http://127.0.0.1:8642/inference`, multipart field `file` = a
**16kHz mono WAV**, `response_format=json` → `{"text": "..."}`.

## Measured numbers (8-second spoken test clip)

| call | round trip |
|---|---|
| first after boot | **54.9 s** — one-time CUDA warmup (kernel/graph init) |
| second | 658 ms |
| third | 432 ms |

Transcription was word-perfect on all three, including the made-up phrase
"say it sidecar".

## Design consequences

1. **Warmup is mandatory at app start.** The app must fire a throwaway inference
   (silence is fine) the moment the sidecar boots, so the user never pays the 55-second
   first-call cost. This is now a v1 requirement, not a v2 nicety.
2. **The warm gap is ~0.5 s for 8 s of speech.** Under the north star's threshold —
   batch is comfortably viable; no streaming pressure yet.
3. Server startup (model → VRAM) takes a few seconds; the app should treat "sidecar
   ready" as an event, not an assumption. Warmup doubles as the readiness probe.
4. **The engine has a metabolism** (added with the hybrid sleep/wake
   feature): after `idle_minutes` of idle (settings.json, default 5,
   0 = never) the coordinator kills the engine, freeing its VRAM;
   the tray reads "engine sleeping — press to talk." A press from sleep
   ALWAYS records — capture needs no engine — while `engine_start` wakes
   it concurrently and `transcribe_waiting` retries until warm (seconds,
   thanks to driver-cached CUDA kernels). "Keep engine awake" in the tray
   pins it hot. The key always works; the user manages nothing.
5. **The engine cannot outlive sayit** (added 2026-08-02, after two
   orphaned whisper-servers held ~1GB of VRAM overnight and starved a
   nightly Ollama job into 5-minute timeouts). Three layers:
   - every spawned engine is assigned to a Windows **job object**
     with `KILL_ON_JOB_CLOSE` — if sayit dies for ANY reason (crash, Task
     Manager, dev-run teardown), the OS kills the engine with it;
   - at boot, sayit **reaps stale** engine processes (`crispasr.exe` or
     `whisper-server.exe`) whose image path matches its own sidecar exe
     (orphans from pre-job-object builds).
     Note the orphan doesn't even cause a port clash you'd notice:
     whisper-server binds with SO_REUSEADDR, so on Windows a second
     instance binds port 8642 alongside the first and both squat VRAM;
   - a named mutex makes sayit **single-instance**, so two app launches
     can't spawn two engines.

   Verify: leave sayit idle past `idle_minutes`, then
   `nvidia-smi --query-gpu=memory.used --format=csv` — sayit should
   contribute ~0 MiB (and `tasklist | findstr "crispasr whisper-server"`
   nothing).
6. **Whisper annotates non-speech in brackets** — a silent take transcribes as
   `[BLANK_AUDIO]`, and markers like `[MUSIC]` / `(door slams)` exist too. Discovered
   when the v1 smoke test pasted `[BLANK_AUDIO]` into Notepad. `transcribe.rs` strips
   bracketed spans before returning text; a silent take therefore returns `""` and the
   coordinator skips injection.
7. **Silence never pastes words nobody said** (added with the silence filter).
   On non-speech, whisper small also invents whole lines ("Thank you.",
   "Thanks for watching!"). Three layers, cheapest first:
   - `silence.rs` refuses a take that is quiet AND shapeless (loudest 30 ms
     window under −50 dBFS, no 180 ms run 12 dB over its own noise floor)
     before the engine is asked — ~0.25 ms for a 5 s take;
   - **opt-in, Whisper only** (`"vad": true` + the model file): whisper-server's Silero VAD
     (`--vad`, flags in `sidecar.rs`) blanks loud non-speech — hiss, hum,
     rumble, breath, key clicks all came back `""`. Off by default because it
     is not free: +76 ms on a 6.7 s spoken clip, +421 ms on a 20 s one (RTX
     2070, interleaved medians), for a benefit not yet shown on a real mic.
     Non-speech gets faster (~125 → ~30 ms). The likely future is per-request
     VAD only for takes the energy gate can't judge;
   - `credits.rs` drops a subtitle credit only when it ends the text.

   With the VAD on, silence never reaches the encoder, so the warmup probe sends
   `vad=false` per request — otherwise it would warm nothing and the first take
   after each wake would pay ~0.4–0.6 s. (Harmless when the VAD is off.)
