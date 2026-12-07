//! First-run companion bootstrap, and the background fetch that brings Nano
//! to machines that finished setup before Linux had it. Downloads are
//! restartable, checksummed, and become visible to the runtime only through
//! an atomic rename.
//!
//! The managed folder holds both engines side by side:
//! `engine/whisper-server` (plus whatever its archive ships) and
//! `engine/crispasr`, with `models/ggml-small.bin` and
//! `models/cohere-transcribe-2-nano-q8_0.gguf`. sayit runs Nano once both of
//! its files are in place (engine.rs), and Whisper small until then.

use crate::engine::Engine;
use crate::platform::Platform;
use base64::Engine as _;
use futures_util::StreamExt;
use minisign_verify::{PublicKey, Signature};
use reqwest::header::RANGE;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{AppHandle, Emitter};

const ENGINE_URL: &str = "https://github.com/ggml-org/whisper.cpp/releases/download/v1.9.1/whisper-bin-ubuntu-x64.tar.gz";
const ENGINE_SHA256: &str = "f3bf3b4369a99b54665b0f19b88483b30de27f25963b0414235dea03198515c5";
const ENGINE_SIZE: u64 = 9_379_235;
const CUDA_MANIFEST_URL: &str = "https://github.com/KhalidAdan/sayit/releases/download/engine-v1.9.1-cuda12.4/engine-linux-x86_64.json";
const CUDA_MANIFEST_SIG_URL: &str = "https://github.com/KhalidAdan/sayit/releases/download/engine-v1.9.1-cuda12.4/engine-linux-x86_64.json.sig";
const UPDATE_PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDI1QjFFMkUzQzJCQ0E2MApSV1JneWlzOExoNWJBbndKMzBOMXdCbmZIS3BaMDhsK0ozOFdOeklsZlBnb1NDSEVlbXo0elhUSgo=";
const MODEL_URL: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small.bin";
const MODEL_SHA256: &str = "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b";
const MODEL_SIZE: u64 = 487_601_967;

/// Nano's engine: CrispASR v0.8.57's `crispasr`, built for CUDA 12.4 / SM 8.6
/// and signed by engine-linux.yml. There is no CPU build to fall back to:
/// when this manifest is missing or fails its signature, Whisper small runs.
const NANO_MANIFEST_URL: &str = "https://github.com/KhalidAdan/sayit/releases/download/engine-crispasr-v0.8.57-cuda12.4/crispasr-linux-x86_64.json";
const NANO_MANIFEST_SIG_URL: &str = "https://github.com/KhalidAdan/sayit/releases/download/engine-crispasr-v0.8.57-cuda12.4/crispasr-linux-x86_64.json.sig";
const NANO_BACKEND: &str = "cuda-12.4-sm86";
/// Nano's weights, pinned to the Hugging Face commit sayit was benched
/// against (docs/cohere-nano-bench.md). The SHA-256 is the file's LFS oid.
/// engine-linux.yml's smoke test downloads the same file.
const NANO_MODEL_URL: &str = "https://huggingface.co/cstr/cohere-transcribe-2.0-nano-GGUF/resolve/9a191d6b52e9f34aeb69411cb801c0ec4931f857/cohere-transcribe-2-nano-q8_0.gguf";
const NANO_MODEL_SHA256: &str = "190d17c4cc5eb57cea55d4b8dae41ec1c033c6f7e8a7bd1efcd526d0cc4e9037";
const NANO_MODEL_SIZE: u64 = 504_498_240;

/// Progress events go to every window, the waveform included, and a
/// background fetch runs while the user dictates: one event per MiB, not
/// one per network chunk.
const PROGRESS_STEP: u64 = 1024 * 1024;

#[derive(Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct EngineSpec {
    backend: String,
    url: String,
    size: u64,
    sha256: String,
    archive_root: String,
}

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Progress<'a> {
    asset: &'a str,
    downloaded: u64,
    total: u64,
    phase: &'a str,
}

fn verify_signed(data: &[u8], signature_b64: &str) -> Result<(), String> {
    let public_text = base64::engine::general_purpose::STANDARD
        .decode(UPDATE_PUBKEY)
        .map_err(|e| e.to_string())?;
    let public_text = std::str::from_utf8(&public_text).map_err(|e| e.to_string())?;
    let signature_text = base64::engine::general_purpose::STANDARD
        .decode(signature_b64.trim())
        .map_err(|e| e.to_string())?;
    let signature_text = std::str::from_utf8(&signature_text).map_err(|e| e.to_string())?;
    let public = PublicKey::decode(public_text).map_err(|e| e.to_string())?;
    let signature = Signature::decode(signature_text).map_err(|e| e.to_string())?;
    public
        .verify(data, &signature, true)
        .map_err(|e| format!("engine manifest signature failed: {e}"))
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(concat!("sayit/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())
}

/// A companion's manifest, trusted only once its signature checks out
/// against the updater key compiled into sayit.
async fn signed_spec(manifest_url: &str, signature_url: &str) -> Result<EngineSpec, String> {
    let client = http_client()?;
    let manifest = client
        .get(manifest_url)
        .send()
        .await
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?
        .bytes()
        .await
        .map_err(|e| e.to_string())?;
    let signature = client
        .get(signature_url)
        .send()
        .await
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?
        .text()
        .await
        .map_err(|e| e.to_string())?;
    verify_signed(&manifest, &signature)?;
    serde_json::from_slice::<EngineSpec>(&manifest).map_err(|e| e.to_string())
}

async fn engine_spec() -> EngineSpec {
    match signed_spec(CUDA_MANIFEST_URL, CUDA_MANIFEST_SIG_URL).await {
        Ok(spec) if spec.backend == "cuda-12.4-sm86" => spec,
        Ok(_) => cpu_spec(),
        Err(e) => {
            println!("[setup] CUDA engine manifest unavailable; using CPU fallback ({e})");
            cpu_spec()
        }
    }
}

fn cpu_spec() -> EngineSpec {
    EngineSpec {
        backend: "cpu-fallback".into(),
        url: ENGINE_URL.into(),
        size: ENGINE_SIZE,
        sha256: ENGINE_SHA256.into(),
        archive_root: "whisper-bin-ubuntu-x64".into(),
    }
}

fn sha256(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

/// Hashing half a gigabyte takes a second or two; keep it off the async
/// workers the key's commands run on.
async fn sha256_off_thread(path: &Path) -> Result<String, String> {
    let path = path.to_owned();
    tauri::async_runtime::spawn_blocking(move || sha256(&path))
        .await
        .map_err(|e| e.to_string())?
}

async fn download(
    app: &AppHandle,
    name: &str,
    url: &str,
    expected_size: u64,
    expected_sha: &str,
    destination: &Path,
) -> Result<(), String> {
    if destination.exists()
        && destination.metadata().map(|m| m.len()).unwrap_or(0) == expected_size
        && sha256_off_thread(destination).await? == expected_sha
    {
        let _ = app.emit(
            "setup_progress",
            Progress {
                asset: name,
                downloaded: expected_size,
                total: expected_size,
                phase: "ready",
            },
        );
        return Ok(());
    }

    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let part = destination.with_extension("part");
    let mut offset = part.metadata().map(|m| m.len()).unwrap_or(0);
    if offset > expected_size {
        let _ = fs::remove_file(&part);
        offset = 0;
    }

    let client = http_client()?;
    let mut request = client.get(url);
    if offset > 0 {
        request = request.header(RANGE, format!("bytes={offset}-"));
    }
    let response = request.send().await.map_err(|e| e.to_string())?;
    let append = offset > 0 && response.status() == reqwest::StatusCode::PARTIAL_CONTENT;
    if !response.status().is_success() {
        return Err(format!("{name} download returned {}", response.status()));
    }
    if !append {
        offset = 0;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .append(append)
        .truncate(!append)
        .open(&part)
        .map_err(|e| e.to_string())?;
    let mut downloaded = offset;
    let mut reported = 0u64;
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        downloaded = downloaded.saturating_add(chunk.len() as u64);
        if downloaded > expected_size {
            let _ = fs::remove_file(&part);
            return Err(format!("{name} download exceeded expected size"));
        }
        file.write_all(&chunk).map_err(|e| e.to_string())?;
        if downloaded - reported >= PROGRESS_STEP || downloaded == expected_size {
            reported = downloaded;
            let _ = app.emit(
                "setup_progress",
                Progress {
                    asset: name,
                    downloaded,
                    total: expected_size,
                    phase: "downloading",
                },
            );
        }
    }
    file.sync_all().map_err(|e| e.to_string())?;
    drop(file);

    if downloaded != expected_size {
        return Err(format!(
            "{name} download is incomplete ({downloaded}/{expected_size} bytes)"
        ));
    }
    let _ = app.emit(
        "setup_progress",
        Progress {
            asset: name,
            downloaded,
            total: expected_size,
            phase: "verifying",
        },
    );
    let actual = sha256_off_thread(&part).await?;
    if actual != expected_sha {
        let _ = fs::remove_file(&part);
        return Err(format!("{name} checksum mismatch"));
    }
    fs::rename(&part, destination).map_err(|e| e.to_string())?;
    Ok(())
}

fn install_engine(
    archive_path: &Path,
    destination: &Path,
    archive_root: &str,
    backend: &str,
) -> Result<(), String> {
    let installed_backend =
        fs::read_to_string(destination.join("sayit-backend")).unwrap_or_default();
    if destination.join("whisper-server").exists() && installed_backend.trim() == backend {
        return Ok(());
    }
    let root = destination
        .parent()
        .ok_or("engine destination has no parent")?;
    fs::create_dir_all(root).map_err(|e| e.to_string())?;
    let staging = root.join("engine.new");
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).map_err(|e| e.to_string())?;

    let gz = flate2::read::GzDecoder::new(File::open(archive_path).map_err(|e| e.to_string())?);
    let mut archive = tar::Archive::new(gz);
    archive
        .unpack(&staging)
        .map_err(|e| format!("engine archive is invalid: {e}"))?;
    let extracted = staging.join(archive_root);
    if !extracted.join("whisper-server").is_file() {
        let _ = fs::remove_dir_all(&staging);
        return Err("engine archive did not contain whisper-server".into());
    }
    let mut permissions = fs::metadata(extracted.join("whisper-server"))
        .map_err(|e| e.to_string())?
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(extracted.join("whisper-server"), permissions)
        .map_err(|e| e.to_string())?;
    fs::write(extracted.join("sayit-backend"), format!("{backend}\n"))
        .map_err(|e| e.to_string())?;

    // Whisper's archive replaces the folder whole, but Nano's program lives
    // in it too: carry that across rather than delete it.
    let nano = nano_files();
    move_files(destination, &extracted, &nano);
    let old = root.join("engine.old");
    let _ = fs::remove_dir_all(&old);
    if destination.exists() {
        if let Err(e) = fs::rename(destination, &old) {
            move_files(&extracted, destination, &nano);
            return Err(e.to_string());
        }
    }
    if let Err(e) = fs::rename(&extracted, destination) {
        if old.exists() {
            let _ = fs::rename(&old, destination);
        }
        move_files(&extracted, destination, &nano);
        return Err(e.to_string());
    }
    let _ = fs::remove_dir_all(&old);
    let _ = fs::remove_dir_all(&staging);
    Ok(())
}

/// Nano's program in `engine/`, and the marker naming its build.
fn nano_files() -> [String; 2] {
    let program = crate::platform::Current::sidecar_exe_name(Engine::Nano);
    [program.to_owned(), marker_name(program)]
}

fn marker_name(program: &str) -> String {
    format!("{program}.backend")
}

/// Move the named files that exist from one folder to the other (same
/// filesystem, so each move is a rename).
fn move_files(from: &Path, to: &Path, names: &[String]) {
    for name in names {
        let source = from.join(name);
        if source.exists() {
            let _ = fs::rename(&source, to.join(name));
        }
    }
}

/// Install one program from a verified archive into `engine/`, beside the
/// programs already there, by renaming it over any older copy. The marker
/// beside it names the build and is written last, so an install cut short
/// is simply redone next time.
fn install_program(
    archive_path: &Path,
    engine_dir: &Path,
    archive_root: &str,
    program: &str,
    backend: &str,
) -> Result<(), String> {
    let target = engine_dir.join(program);
    let marker = engine_dir.join(marker_name(program));
    if target.is_file() && fs::read_to_string(&marker).unwrap_or_default().trim() == backend {
        return Ok(());
    }
    let root = engine_dir
        .parent()
        .ok_or("engine destination has no parent")?;
    fs::create_dir_all(engine_dir).map_err(|e| e.to_string())?;
    let staging = root.join(format!("{program}.new"));
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).map_err(|e| e.to_string())?;

    let result = (|| -> Result<(), String> {
        let gz = flate2::read::GzDecoder::new(File::open(archive_path).map_err(|e| e.to_string())?);
        tar::Archive::new(gz)
            .unpack(&staging)
            .map_err(|e| format!("{program} archive is invalid: {e}"))?;
        let extracted = staging.join(archive_root).join(program);
        if !extracted.is_file() {
            return Err(format!("{program} archive did not contain {program}"));
        }
        fs::set_permissions(&extracted, fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
        fs::rename(&extracted, &target).map_err(|e| e.to_string())?;
        fs::write(&marker, format!("{backend}\n")).map_err(|e| e.to_string())
    })();
    let _ = fs::remove_dir_all(&staging);
    result
}

fn copy_local_soundpack(managed: &Path) {
    let destination = managed.join("soundpack");
    if destination.exists() {
        return;
    }
    let Some(source) = crate::paths::soundpack_dir() else {
        return;
    };
    if source == destination {
        return;
    }
    if fs::create_dir_all(&destination).is_err() {
        return;
    }
    for slot in [
        "press.mp3",
        "press.ogg",
        "press.wav",
        "refuse.ogg",
        "refuse.wav",
    ] {
        let from = source.join(slot);
        if from.exists() {
            let _ = fs::copy(from, destination.join(slot));
        }
    }
}

pub async fn ensure(app: &AppHandle) -> Result<(), String> {
    let managed = crate::paths::managed_dir();
    fs::create_dir_all(&managed).map_err(|e| e.to_string())?;
    copy_local_soundpack(&managed);

    let downloads = managed.join("downloads");
    if crate::paths::sidecar_exe(Engine::Whisper).is_err() {
        let engine = engine_spec().await;
        let archive = downloads.join(format!("whisper-{}.tar.gz", engine.backend));
        download(
            app,
            "Whisper engine",
            &engine.url,
            engine.size,
            &engine.sha256,
            &archive,
        )
        .await?;
        install_engine(
            &archive,
            &managed.join("engine"),
            &engine.archive_root,
            &engine.backend,
        )?;
    }

    download(
        app,
        "Whisper model",
        MODEL_URL,
        MODEL_SIZE,
        MODEL_SHA256,
        &managed.join("models/ggml-small.bin"),
    )
    .await?;

    // Nano is the engine sayit prefers, but never a reason for setup to
    // fail: without it Whisper small runs, and the next launch tries again.
    if let Err(e) = ensure_nano(app).await {
        println!("[setup] Nano not installed; Whisper small runs instead ({e})");
    }
    Ok(())
}

/// Set while Nano's files are being fetched, so setup and the background
/// fetch never write the same `.part` file at once.
static NANO_BUSY: AtomicBool = AtomicBool::new(false);

struct NanoClaim;

impl NanoClaim {
    fn take() -> Option<Self> {
        (!NANO_BUSY.swap(true, Ordering::SeqCst)).then_some(NanoClaim)
    }
}

impl Drop for NanoClaim {
    fn drop(&mut self) {
        NANO_BUSY.store(false, Ordering::SeqCst);
    }
}

/// The oldest GPU Nano's companion has kernels for: SM 8.6, the RTX 30
/// series. Newer GPUs compile its PTX; older ones can't run it at all.
const NANO_MIN_COMPUTE: (u32, u32) = (8, 6);

/// Nano's companion is a CUDA build with no CPU fallback, so it is fetched
/// only where it can start: the NVIDIA kernel driver loaded, and no GPU
/// older than the companion's kernels. Anywhere else it would only download
/// 900 MB and then fail to warm, where Whisper small (with its CPU build)
/// works. Runs nvidia-smi, so it is kept off the async workers.
async fn nano_can_run_here() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(|| -> Result<(), String> {
        if !Path::new("/proc/driver/nvidia/version").exists() {
            return Err("no NVIDIA driver loaded, and Nano's engine is a CUDA build".into());
        }
        // nvidia-smi ships with the driver; if it can't answer, the driver
        // check above is all there is to go on.
        let reported = std::process::Command::new("nvidia-smi")
            .args(["--query-gpu=compute_cap", "--format=csv,noheader"])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .and_then(|out| oldest_compute(&String::from_utf8_lossy(&out.stdout)));
        match reported {
            Some(cap) if cap < NANO_MIN_COMPUTE => Err(format!(
                "a GPU here is compute capability {}.{}, and Nano's engine needs {}.{} or newer",
                cap.0, cap.1, NANO_MIN_COMPUTE.0, NANO_MIN_COMPUTE.1
            )),
            _ => Ok(()),
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The oldest GPU in nvidia-smi's `compute_cap` answer, one line per GPU
/// ("8.6"). The oldest, because nvidia-smi and CUDA may not number the
/// GPUs alike, so any of them could be the one the engine picks.
fn oldest_compute(text: &str) -> Option<(u32, u32)> {
    text.lines()
        .filter_map(|line| {
            let (major, minor) = line.trim().split_once('.')?;
            Some((major.parse().ok()?, minor.parse().ok()?))
        })
        .min()
}

/// Whether a file sayit would find for Nano is actually on disk.
fn present(found: Result<PathBuf, String>) -> bool {
    found.map(|path| path.is_file()).unwrap_or(false)
}

/// Fetch, verify and install whichever of Nano's two files is missing, into
/// the managed folder: `engine/crispasr` from the signed companion manifest,
/// and the model pinned by checksum. Each becomes visible only by an atomic
/// rename after it verifies, so a half-fetched Nano is never chosen.
async fn ensure_nano(app: &AppHandle) -> Result<(), String> {
    nano_can_run_here().await?;
    fetch_nano(app).await
}

/// `ensure_nano` without the GPU check, for callers that already made it.
async fn fetch_nano(app: &AppHandle) -> Result<(), String> {
    let _claim = NanoClaim::take().ok_or("Nano is already being fetched")?;
    let managed = crate::paths::managed_dir();

    if !present(crate::paths::sidecar_exe(Engine::Nano)) {
        let spec = signed_spec(NANO_MANIFEST_URL, NANO_MANIFEST_SIG_URL)
            .await
            .map_err(|e| format!("Nano engine manifest unavailable: {e}"))?;
        if spec.backend != NANO_BACKEND {
            return Err(format!(
                "Nano engine manifest is for {}, not {NANO_BACKEND}",
                spec.backend
            ));
        }
        let archive = managed
            .join("downloads")
            .join(format!("crispasr-{}.tar.gz", spec.backend));
        download(
            app,
            "Nano engine",
            &spec.url,
            spec.size,
            &spec.sha256,
            &archive,
        )
        .await?;
        let engine_dir = managed.join("engine");
        let (from, root) = (archive.clone(), spec.archive_root.clone());
        tauri::async_runtime::spawn_blocking(move || {
            install_program(
                &from,
                &engine_dir,
                &root,
                crate::platform::Current::sidecar_exe_name(Engine::Nano),
                NANO_BACKEND,
            )
        })
        .await
        .map_err(|e| e.to_string())??;
        // Installed and marked; the archive is half a gigabyte of nothing now.
        let _ = fs::remove_file(&archive);
    }

    if !present(crate::paths::model(Engine::Nano)) {
        download(
            app,
            "Nano model",
            NANO_MODEL_URL,
            NANO_MODEL_SIZE,
            NANO_MODEL_SHA256,
            &managed.join("models").join(Engine::Nano.model_file()),
        )
        .await?;
    }
    Ok(())
}

/// Machines that finished setup before Linux had Nano never run setup
/// again. At boot, fetch whatever of Nano is missing in the background.
/// Nothing waits on it: Whisper small keeps answering the key, and the next
/// engine start (a wake from idle sleep, or the next launch) picks Nano once
/// both files are verified and in place. A fetch cut short resumes from its
/// `.part` file at the next launch.
pub fn fetch_nano_in_background(app: &AppHandle) {
    if crate::paths::engine_files(Engine::Nano).is_ok() {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(why) = nano_can_run_here().await {
            println!("[setup] Nano not fetched: {why}");
            return;
        }
        println!("[setup] Nano not found; fetching it in the background, Whisper small answers meanwhile");
        match fetch_nano(&app).await {
            Ok(()) => match crate::paths::engine_files(Engine::Nano) {
                Ok(_) => println!("[setup] Nano verified; it takes over at the next engine start"),
                Err(why) => println!("[setup] Nano fetched, but sayit still can't find it: {why}"),
            },
            Err(e) => println!("[setup] Nano not installed; Whisper small keeps running ({e})"),
        }
    });
}

/// Is there an engine sayit can run: Nano, or Whisper behind it?
pub fn assets_ready() -> bool {
    crate::sidecar::locate().is_ok()
}

/// For Diagnostics: the engine sayit would start now, or where Whisper's
/// files go when there is none yet.
pub fn paths() -> (PathBuf, PathBuf) {
    match crate::sidecar::locate() {
        Ok(found) => (found.exe, found.model),
        Err(_) => (
            crate::paths::managed_dir().join("engine/whisper-server"),
            crate::paths::managed_dir().join("models/ggml-small.bin"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sayit-assets-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A gzipped tar holding `root/<name>` for each (name, bytes).
    fn archive(dir: &Path, root: &str, files: &[(&str, &[u8])]) -> PathBuf {
        let path = dir.join(format!("{root}.tar.gz"));
        let gz = flate2::write::GzEncoder::new(
            File::create(&path).unwrap(),
            flate2::Compression::fast(),
        );
        let mut tar = tar::Builder::new(gz);
        for (name, bytes) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, format!("{root}/{name}"), *bytes)
                .unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
        path
    }

    #[test]
    fn the_oldest_gpu_decides() {
        assert_eq!(
            oldest_compute(
                "8.6
"
            ),
            Some((8, 6))
        );
        assert_eq!(
            oldest_compute(
                "8.9
7.5
"
            ),
            Some((7, 5))
        );
        assert_eq!(
            oldest_compute(
                "12.0
"
            ),
            Some((12, 0))
        );
        assert_eq!(oldest_compute(""), None);
        assert_eq!(
            oldest_compute(
                "[N/A]
"
            ),
            None
        );
        // Ordered as versions: 12.0 is newer than 8.6, 7.5 older.
        assert!((12, 0) >= NANO_MIN_COMPUTE);
        assert!((7, 5) < NANO_MIN_COMPUTE);
    }

    #[test]
    fn nano_installs_beside_whisper_without_touching_it() {
        let dir = scratch("beside");
        let engine = dir.join("engine");
        fs::create_dir_all(&engine).unwrap();
        fs::write(engine.join("whisper-server"), b"whisper").unwrap();
        fs::write(engine.join("sayit-backend"), "cuda-12.4-sm86\n").unwrap();
        let nano = archive(
            &dir,
            "crispasr-cuda",
            &[
                ("crispasr", b"nano".as_slice()),
                ("LICENSE", b"MIT".as_slice()),
            ],
        );

        install_program(&nano, &engine, "crispasr-cuda", "crispasr", NANO_BACKEND).unwrap();

        assert_eq!(fs::read(engine.join("crispasr")).unwrap(), b"nano");
        let mode = fs::metadata(engine.join("crispasr"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
        assert_eq!(
            fs::read_to_string(engine.join("crispasr.backend"))
                .unwrap()
                .trim(),
            NANO_BACKEND
        );
        assert_eq!(fs::read(engine.join("whisper-server")).unwrap(), b"whisper");
        assert!(!dir.join("crispasr.new").exists(), "staging is cleaned up");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_installed_nano_of_the_same_build_is_left_alone() {
        let dir = scratch("same");
        let engine = dir.join("engine");
        fs::create_dir_all(&engine).unwrap();
        fs::write(engine.join("crispasr"), b"installed").unwrap();
        fs::write(engine.join("crispasr.backend"), format!("{NANO_BACKEND}\n")).unwrap();
        // Not even opened: the marker already names this build.
        let missing = dir.join("no-such-archive.tar.gz");
        install_program(&missing, &engine, "crispasr-cuda", "crispasr", NANO_BACKEND).unwrap();
        assert_eq!(fs::read(engine.join("crispasr")).unwrap(), b"installed");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_archive_without_the_program_installs_nothing() {
        let dir = scratch("empty");
        let engine = dir.join("engine");
        let wrong = archive(
            &dir,
            "crispasr-cuda",
            &[("README", b"no exe here".as_slice())],
        );
        let why = install_program(&wrong, &engine, "crispasr-cuda", "crispasr", NANO_BACKEND)
            .unwrap_err();
        assert!(why.contains("did not contain crispasr"), "{why}");
        assert!(!engine.join("crispasr").exists());
        assert!(!engine.join("crispasr.backend").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_whisper_reinstall_keeps_nano() {
        let dir = scratch("reinstall");
        let engine = dir.join("engine");
        fs::create_dir_all(&engine).unwrap();
        fs::write(engine.join("whisper-server"), b"old whisper").unwrap();
        fs::write(engine.join("sayit-backend"), "cpu-fallback\n").unwrap();
        fs::write(engine.join("crispasr"), b"nano").unwrap();
        fs::write(engine.join("crispasr.backend"), format!("{NANO_BACKEND}\n")).unwrap();
        let whisper = archive(
            &dir,
            "whisper-cuda",
            &[("whisper-server", b"new whisper".as_slice())],
        );

        install_engine(&whisper, &engine, "whisper-cuda", "cuda-12.4-sm86").unwrap();

        assert_eq!(
            fs::read(engine.join("whisper-server")).unwrap(),
            b"new whisper"
        );
        assert_eq!(fs::read(engine.join("crispasr")).unwrap(), b"nano");
        assert!(engine.join("crispasr.backend").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
