# Architecture — how sayit sits in the machine

One diagram, kept honest: if the code and this drawing disagree, one of
them is a bug. See the north star for why the shape is this way.

```mermaid
flowchart TD
    subgraph HW["Hardware"]
        KB[Keyboard]
        MIC[Microphone]
        GPU["RTX 2070 (CUDA)"]
        SPK[Speakers]
    end

    subgraph OS["Windows"]
        HOTAPI["Global hotkey API"]
        WASAPI["Audio (WASAPI)"]
        CLIP[Clipboard]
        FOCUS["Whatever app has focus"]
        TRAYAREA[System tray]
    end

    subgraph APP["sayit process"]
        subgraph STAGES["The stages — touch the OS"]
            HOT["platform/ (trigger)"]
            CAP[capture.rs]
            TRA[transcribe.rs]
            INJ["platform/ (paste)"]
            SND[sounds.rs]
            TRY["platform/ (tray)"]
            SIDE[sidecar.rs]
        end
        COORD["coordinator.rs — makes decisions"]
        subgraph UI["ui/ (RUNE) — draws"]
            WAVE["pill.rs (overlay window)"]
            WINDOWS["dictionary.rs, setup.rs"]
        end
    end

    subgraph EXT["Sidecar process"]
        WS["crispasr.exe (Nano) or whisper-server.exe"]
    end

    subgraph DISK["Disk"]
        MODEL["models/cohere-transcribe-2-nano-q8_0.gguf or ggml-small.bin"]
        VAD["models/ggml-silero-v5.1.2.bin (opt-in)"]
        PACK["soundpack/*.ogg|wav"]
        GAPLOG["gap-log.csv"]
    end

    KB --> HOTAPI --> HOT
    HOT -- "Pressed / Released" --> COORD
    COORD -- "StartCapture / Transcribe / Inject" --> STAGES
    MIC --> WASAPI --> CAP
    CAP -- "mic level every 50ms" --> WAVE
    CAP -- "16kHz mono f32" --> TRA
    TRA -- "WAV over localhost HTTP" --> WS
    WS --> GPU
    MODEL --> WS
    VAD -- "--vad (Whisper only)" --> WS
    SIDE -- "spawn / warmup / kill" --> WS
    INJ -- "set text + Ctrl+V" --> CLIP --> FOCUS
    PACK --> SND --> SPK
    TRY --> TRAYAREA
    COORD -- "Tray" --> TRY
    COORD -- "Pill (one word: what the take is doing)" --> WAVE
    COORD -- "LogGap" --> GAPLOG
```

Three sentences that summarize the whole design:

1. **The stages touch the OS, the coordinator makes decisions, the sidecar
   thinks** — every arrow at the coordinator is either an event in or an
   effect out; that seam is the whole contract, and coordinator.rs can be
   tested without a machine attached to it.
2. The four pipeline stages (hotkey → capture → transcribe → inject) never
   talk to each other — audio and text flow forward through the
   coordinator, and each stage can be replaced without the others noticing.
3. Everything stays on this machine: the model is a child process on
   localhost, the audio dies after transcription, and the only artifacts
   are the text at your cursor and a row in gap-log.csv.
```
