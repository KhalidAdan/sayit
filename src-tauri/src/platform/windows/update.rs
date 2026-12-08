//! Windows self-update, arranged so that an update can never leave sayit
//! closed with dictation dead.
//!
//! Startup only checks and downloads. Installing waits for a person: the
//! installer has to replace sayit.exe, so sayit must be closed while it
//! runs, and the MSI asks for a UAC answer. On 2026-12-07 the old flow
//! installed at startup. sayit quit, the UAC prompt went unanswered for 31
//! minutes, the installer gave up, and nothing started sayit again
//! (docs/updates.md).
//!
//! Now a downloaded update adds "Update to vX — restarts sayit" to the
//! tray. Picking it starts a hidden PowerShell helper, then the installer,
//! and then sayit exits. The helper waits for the installer, stops it if it
//! is still running after `INSTALL_LIMIT`, and starts sayit again whatever
//! happened: installed, declined, timed out, or failed.

use super::WindowsBackend;
use crate::platform::Platform;
use base64::Engine as _;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::UpdaterExt;

/// How long the helper lets the installer run. A real install finishes in
/// well under a minute, so anything longer is a prompt nobody is answering.
/// (The 2026-12-07 prompt held msiexec for 31 minutes.)
const INSTALL_LIMIT: Duration = Duration::from_secs(5 * 60);

/// The helper's one line: what the installer did, and whether sayit
/// started again. It stays until the next update is downloaded.
const OUTCOME_FILE: &str = "outcome.txt";

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Tauri's WiX bundle. It installs per machine, so it asks for UAC.
    Msi,
    /// Tauri's NSIS bundle. It installs per user by default: no UAC.
    Nsis,
}

/// A signature-checked installer on disk, waiting for the tray click.
pub(super) struct Staged {
    version: String,
    installer: PathBuf,
    kind: Kind,
}

/// The tray item's words.
pub(super) fn label(version: &str) -> String {
    format!("Update to v{version} — restarts sayit")
}

/// Holds the downloaded installer, its log, and the helper's outcome.
fn work_dir() -> PathBuf {
    std::env::temp_dir().join("sayit-update")
}

/// Startup: say how the last install went, then check and download.
/// Nothing is installed here; that waits for `install`.
pub(super) async fn check(app: AppHandle) {
    let dir = work_dir();
    if let Ok(line) = std::fs::read_to_string(dir.join(OUTCOME_FILE)) {
        println!("[update] last install: {}", line.trim());
    }
    // A dev or plain cargo build has no installer of its own. The updater
    // would hand it the release MSI, which installs over the installed copy
    // and restarts that one, not this.
    if tauri::utils::platform::bundle_type().is_none() {
        println!("[update] not an installed copy — not checking for updates");
        return;
    }
    let updater = match app.updater() {
        Ok(u) => u,
        Err(e) => {
            eprintln!("[update] updater unavailable: {e}");
            return;
        }
    };
    let update = match updater.check().await {
        Ok(Some(update)) => update,
        Ok(None) => {
            println!("[update] up to date");
            return;
        }
        Err(e) => {
            eprintln!("[update] check failed (offline is fine): {e}");
            return;
        }
    };
    let version = update.version.clone();
    println!("[update] v{version} available — downloading");
    // download() checks the signature against the pubkey in tauri.conf.json.
    let bytes = match update.download(|_, _| {}, || {}).await {
        Ok(bytes) => bytes,
        Err(e) => {
            eprintln!("[update] download failed: {e}");
            return;
        }
    };
    let staged = match stage(&dir, &version, &bytes) {
        Ok(staged) => staged,
        Err(e) => {
            eprintln!("[update] v{version} not saved: {e}");
            return;
        }
    };
    println!(
        "[update] v{version} downloaded and verified; nothing installs until \"{}\" is picked in the tray",
        label(&version)
    );
    let backend = app.state::<Arc<WindowsBackend>>();
    backend.update.lock().unwrap().replace(staged);
    if let Err(e) = super::tray::offer_update(&backend, &app, &version) {
        eprintln!("[update] couldn't add the tray item: {e}");
    }
    let _ = app.emit("update_waiting", version);
}

/// The tray's "Update to vX". Start the helper and the installer, then exit
/// so the installer can replace sayit.exe. If either can't start, sayit
/// stays up and keeps the update on offer.
pub(super) fn install(app: &AppHandle) {
    let backend = app.state::<Arc<WindowsBackend>>();
    let Some(staged) = backend.update.lock().unwrap().take() else {
        return;
    };
    match launch(&staged) {
        Ok(()) => {
            println!(
                "[update] installing v{}; sayit closes now and starts again when the installer is done",
                staged.version
            );
            app.exit(0);
        }
        Err(e) => {
            eprintln!("[update] v{} not installed: {e}", staged.version);
            backend.set_tray_status(&format!("update didn't start — {e}"));
            backend.update.lock().unwrap().replace(staged);
        }
    }
}

fn stage(dir: &Path, version: &str, bytes: &[u8]) -> Result<Staged, String> {
    let kind = sniff(bytes).ok_or("the download is neither an MSI nor an installer .exe")?;
    // One update at a time: whatever an earlier attempt left here goes.
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).map_err(|e| format!("can't create {}: {e}", dir.display()))?;
    let name = match kind {
        Kind::Msi => format!("sayit_{version}_x64.msi"),
        Kind::Nsis => format!("sayit_{version}_x64-setup.exe"),
    };
    let installer = dir.join(name);
    std::fs::write(&installer, bytes)
        .map_err(|e| format!("can't write {}: {e}", installer.display()))?;
    Ok(Staged {
        version: version.to_string(),
        installer,
        kind,
    })
}

/// Which installer the download is, from its first bytes. latest.json
/// points an MSI-installed sayit at the MSI and an NSIS-installed one at
/// the setup .exe (docs/updates.md); the bytes settle it either way.
fn sniff(bytes: &[u8]) -> Option<Kind> {
    // An MSI is an OLE compound file.
    const COMPOUND_FILE: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
    if bytes.starts_with(&COMPOUND_FILE) {
        Some(Kind::Msi)
    } else if bytes.starts_with(b"MZ") {
        Some(Kind::Nsis)
    } else {
        None
    }
}

/// The helper starts first: once an installer is running, something must be
/// there to bring sayit back. The helper then waits on its stdin for the
/// installer's process id; "0" or a closed pipe makes it stand down.
fn launch(staged: &Staged) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("can't find sayit.exe: {e}"))?;
    let dir = staged.installer.parent().unwrap_or(Path::new("."));
    let script = helper_script(&Plan {
        sayit_pid: std::process::id(),
        sayit_exe: &exe,
        version: &staged.version,
        limit: INSTALL_LIMIT,
        outcome: &dir.join(OUTCOME_FILE),
    });
    let mut helper =
        spawn_helper(&script).map_err(|e| format!("the restart helper couldn't start: {e}"))?;
    let mut to_helper = helper
        .stdin
        .take()
        .ok_or("the restart helper has no stdin")?;

    let mut installer = installer_command(staged, &dir.join("installer.log"));
    installer
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut installer = match spawn_outside_job(&mut installer, 0) {
        Ok(child) => child,
        Err(e) => {
            let _ = writeln!(to_helper, "0");
            return Err(format!("the installer couldn't start: {e}"));
        }
    };
    if let Err(e) = writeln!(to_helper, "{}", installer.id()) {
        // The helper is gone, so nothing would start sayit again. Stop the
        // installer before it gets anywhere and stay up.
        let _ = installer.kill();
        return Err(format!("the restart helper stopped listening: {e}"));
    }
    drop(to_helper);
    Ok(())
}

fn installer_command(staged: &Staged, log: &Path) -> Command {
    match staged.kind {
        Kind::Msi => {
            let mut command = Command::new(system32("msiexec.exe"));
            // /passive: a progress bar and nothing to click but UAC.
            // /norestart: a reboot prompt would keep sayit closed until it was
            // answered; the helper starts sayit instead. No AUTOLAUNCHAPP
            // either: the helper is the one way sayit comes back, so it always
            // comes back the same way, as the user who picked the update.
            command
                .arg("/i")
                .arg(&staged.installer)
                .args(["/passive", "/norestart", "/l*"])
                .arg(log);
            command
        }
        Kind::Nsis => {
            let mut command = Command::new(&staged.installer);
            // /P: passive. /UPDATE: keep shortcuts and the autostart entry.
            // No /R: the helper starts sayit again.
            command.args(["/P", "/UPDATE"]);
            command
        }
    }
}

fn system32(program: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    PathBuf::from(root).join("System32").join(program)
}

fn spawn_helper(script: &str) -> std::io::Result<Child> {
    let mut command = Command::new(system32(r"WindowsPowerShell\v1.0\powershell.exe"));
    command
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden"])
        .arg("-EncodedCommand")
        .arg(encode_command(script))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    spawn_outside_job(&mut command, CREATE_NO_WINDOW)
}

/// sayit's exit must not take the helper or the installer with it. sayit
/// is not normally in a job, but a launcher may have put it in one: ask to
/// leave it, and if the job forbids that, start inside it anyway.
fn spawn_outside_job(command: &mut Command, flags: u32) -> std::io::Result<Child> {
    command.creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB);
    command.spawn().or_else(|_| {
        command.creation_flags(flags);
        command.spawn()
    })
}

/// powershell -EncodedCommand takes base64 of UTF-16LE: no command-line
/// quoting can go wrong, whatever the paths contain.
fn encode_command(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// A PowerShell single-quoted literal. Inside one, only quote characters
/// mean anything, and PowerShell treats the typographic single quotes as
/// quotes too. Each is escaped by doubling it.
fn ps_quote(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('\'');
    for c in text.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            quoted.push(c);
        }
        quoted.push(c);
    }
    quoted.push('\'');
    quoted
}

struct Plan<'a> {
    sayit_pid: u32,
    sayit_exe: &'a Path,
    version: &'a str,
    limit: Duration,
    outcome: &'a Path,
}

/// The helper. Handles to sayit and the installer are taken at once, so a
/// process id reused later can't fool the waits.
fn helper_script(plan: &Plan) -> String {
    let exe = ps_quote(&plan.sayit_exe.to_string_lossy());
    let exe_dir = ps_quote(
        &plan
            .sayit_exe
            .parent()
            .map(|dir| dir.to_string_lossy().into_owned())
            .unwrap_or_default(),
    );
    let outcome = ps_quote(&plan.outcome.to_string_lossy());
    let version = ps_quote(plan.version);
    let sayit_pid = plan.sayit_pid;
    let limit_ms = plan.limit.as_millis().min(i32::MAX as u128);
    let limit_text = match plan.limit.as_secs() {
        s if s >= 60 && s % 60 == 0 => format!("{} minutes", s / 60),
        s => format!("{s} seconds"),
    };
    format!(
        r#"$ErrorActionPreference = 'SilentlyContinue'
$sayit = Get-Process -Id {sayit_pid}
if ($sayit) {{ $null = $sayit.Handle }}
$line = [Console]::In.ReadLine()
$id = 0
if (-not [int]::TryParse([string]$line, [ref]$id) -or $id -le 0) {{ exit }}
$installer = Get-Process -Id $id
if ($installer) {{ $null = $installer.Handle }}
if (-not $installer) {{
  $what = 'the installer ended before the helper could watch it'
}} elseif ($installer.WaitForExit({limit_ms})) {{
  $what = "the installer exited with code $($installer.ExitCode)"
}} else {{
  Stop-Process -Id $id -Force
  $what = 'the installer was still running after {limit_text}, so it was stopped'
}}
if ($sayit -and -not $sayit.WaitForExit(60000)) {{ $sayit.Kill(); $null = $sayit.WaitForExit(5000) }}
try {{
  Start-Process -FilePath {exe} -WorkingDirectory {exe_dir} -ErrorAction Stop
  $back = 'sayit started again'
}} catch {{
  $back = "sayit could not start again: $($_.Exception.Message)"
}}
$stamp = (Get-Date).ToString('s')
[IO.File]::WriteAllText({outcome}, "$stamp v" + {version} + ": $what; $back")
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::time::Instant;

    #[test]
    fn sniff_tells_msi_from_exe() {
        let msi = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1, 0, 0];
        assert_eq!(sniff(&msi), Some(Kind::Msi));
        assert_eq!(sniff(b"MZ\x90\x00"), Some(Kind::Nsis));
        assert_eq!(sniff(b"PK\x03\x04"), None);
        assert_eq!(sniff(b""), None);
    }

    #[test]
    fn ps_quote_doubles_every_kind_of_single_quote() {
        assert_eq!(ps_quote(r"C:\plain"), r"'C:\plain'");
        assert_eq!(ps_quote("it's"), "'it''s'");
        assert_eq!(
            ps_quote("\u{2019}x\u{2018}"),
            "'\u{2019}\u{2019}x\u{2018}\u{2018}'"
        );
        // $, backticks and double quotes are inert inside single quotes.
        assert_eq!(ps_quote("$env:x `n \"y\""), "'$env:x `n \"y\"'");
    }

    #[test]
    fn msi_installs_passively_without_reboot_or_autolaunch() {
        let staged = Staged {
            version: "9.9.9".into(),
            installer: PathBuf::from(r"C:\tmp dir\sayit_9.9.9_x64.msi"),
            kind: Kind::Msi,
        };
        let command = installer_command(&staged, Path::new(r"C:\tmp dir\installer.log"));
        assert!(command
            .get_program()
            .to_string_lossy()
            .to_ascii_lowercase()
            .ends_with(r"system32\msiexec.exe"));
        let args: Vec<_> = command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "/i",
                r"C:\tmp dir\sayit_9.9.9_x64.msi",
                "/passive",
                "/norestart",
                "/l*",
                r"C:\tmp dir\installer.log"
            ]
        );
    }

    #[test]
    fn nsis_updates_passively_and_leaves_the_restart_to_the_helper() {
        let staged = Staged {
            version: "9.9.9".into(),
            installer: PathBuf::from(r"C:\tmp\sayit_9.9.9_x64-setup.exe"),
            kind: Kind::Nsis,
        };
        let command = installer_command(&staged, Path::new("unused"));
        assert_eq!(command.get_program(), staged.installer.as_os_str());
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args, ["/P", "/UPDATE"]);
    }

    #[test]
    fn stage_keeps_only_the_new_installer() {
        let dir = std::env::temp_dir().join(format!("sayit-stage-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(OUTCOME_FILE), "old").unwrap();
        let staged = stage(&dir, "9.9.9", b"MZrest").unwrap();
        assert_eq!(staged.kind, Kind::Nsis);
        assert_eq!(std::fs::read(&staged.installer).unwrap(), b"MZrest");
        assert!(!dir.join(OUTCOME_FILE).exists());
        assert!(stage(&dir, "9.9.9", b"nope").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // The helper end to end, with stand-ins: short-lived children play sayit
    // and the installer, and rundll32 (which exits at once, without a
    // window, when given no arguments) plays the restarted sayit. Nothing
    // real is installed, stopped, or started.

    /// A folder whose name needs every kind of quoting care.
    fn odd_dir(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "sayit helper {test} {} it's $HOME & 100% ‘odd’",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A quiet child running `cmd /c <line>`.
    fn stand_in(line: &str) -> Child {
        Command::new(system32("cmd.exe"))
            .args(["/c", line])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    /// Plays sayit: alive when the helper starts, gone a moment later.
    fn exiting_sayit() -> Child {
        stand_in("ping -n 2 127.0.0.1 >nul")
    }

    fn run_helper(plan: &Plan, installer: Option<&Child>) -> String {
        let mut helper = spawn_helper(&helper_script(plan)).unwrap();
        let mut to_helper = helper.stdin.take().unwrap();
        writeln!(to_helper, "{}", installer.map_or(0, Child::id)).unwrap();
        drop(to_helper);
        assert!(helper.wait().unwrap().success());
        std::fs::read_to_string(plan.outcome).unwrap_or_default()
    }

    #[test]
    fn helper_reports_the_exit_code_and_starts_sayit_again() {
        let dir = odd_dir("exit");
        let outcome = dir.join(OUTCOME_FILE);
        let restart = system32("rundll32.exe");
        let mut sayit = exiting_sayit();
        // Lives long enough for PowerShell to start and watch it.
        let mut installer = stand_in("ping -n 6 127.0.0.1 >nul & exit /b 1602");
        let plan = Plan {
            sayit_pid: sayit.id(),
            sayit_exe: &restart,
            version: "9.9.9",
            limit: Duration::from_secs(60),
            outcome: &outcome,
        };
        let line = run_helper(&plan, Some(&installer));
        assert!(
            line.contains("v9.9.9: the installer exited with code 1602"),
            "{line}"
        );
        assert!(line.ends_with("sayit started again"), "{line}");
        let _ = (sayit.wait(), installer.wait());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn helper_stops_an_installer_nobody_finishes() {
        let dir = odd_dir("limit");
        let outcome = dir.join(OUTCOME_FILE);
        let missing = dir.join("no such sayit.exe");
        let mut sayit = exiting_sayit();
        let mut installer = Command::new(system32("PING.EXE"))
            .args(["-n", "30", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let plan = Plan {
            sayit_pid: sayit.id(),
            sayit_exe: &missing,
            version: "9.9.9",
            limit: Duration::from_secs(2),
            outcome: &outcome,
        };
        let started = Instant::now();
        let line = run_helper(&plan, Some(&installer));
        assert!(started.elapsed() < Duration::from_secs(20), "{line}");
        assert!(
            line.contains("still running after 2 seconds, so it was stopped"),
            "{line}"
        );
        assert!(line.contains("sayit could not start again"), "{line}");
        assert!(
            installer.try_wait().unwrap().is_some(),
            "installer still running"
        );
        let _ = sayit.wait();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn helper_stands_down_without_an_installer() {
        let dir = odd_dir("none");
        let outcome = dir.join(OUTCOME_FILE);
        let restart = system32("rundll32.exe");
        let mut sayit = exiting_sayit();
        let plan = Plan {
            sayit_pid: sayit.id(),
            sayit_exe: &restart,
            version: "9.9.9",
            limit: Duration::from_secs(60),
            outcome: &outcome,
        };
        assert_eq!(run_helper(&plan, None), "");
        assert!(!outcome.exists());
        let _ = sayit.wait();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
