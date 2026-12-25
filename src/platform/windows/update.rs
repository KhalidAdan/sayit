//! Windows self-update: run the release's own installer over this install.
//! It swaps the files and starts the new sayit; no rollback machinery
//! needed on our side.
//!
//! sayit has to close for that, and the msi then waits at a Windows
//! permission prompt. So the installer only ever starts from the tray: you
//! just clicked, so you are there to answer. Started at launch, it once left
//! sayit closed behind a prompt nobody saw.

use super::tray;
use crate::update::Update;
use crate::App;
use std::fs;
use std::path::Path;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOW;

pub(super) async fn check(app: App) {
    if let Some(update) = crate::update::fetch(targets()).await {
        println!("[update] v{} ready in the tray", update.version);
        tray::offer(&app, update);
    }
}

/// The release entries that fit this install, best first. An update must
/// come from the same kind of installer as the install it replaces; the
/// setup exe leaves its uninstaller beside us and the msi doesn't.
fn targets() -> &'static [&'static str] {
    let by_setup_exe =
        std::env::current_exe().is_ok_and(|exe| exe.with_file_name("uninstall.exe").exists());
    if by_setup_exe {
        &["windows-x86_64-nsis", "windows-x86_64"]
    } else {
        &["windows-x86_64-msi", "windows-x86_64"]
    }
}

/// Start the installer. It can only replace this exe once sayit has quit.
pub(super) fn install(update: &Update) -> Result<(), String> {
    let dir = std::env::temp_dir().join(format!(
        "sayit-{}-updater-{}",
        update.version,
        std::process::id()
    ));
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // An exe starts with "MZ". The msi has to be opened by msiexec.
    let is_exe = update.bytes.starts_with(b"MZ");
    let extension = if is_exe { "exe" } else { "msi" };
    let installer = dir.join(format!("sayit-{}-installer.{extension}", update.version));
    fs::write(&installer, &update.bytes).map_err(|e| e.to_string())?;

    if is_exe {
        // Show progress only (/P), restart sayit after (/R).
        return open(&installer, "/P /R /UPDATE /ARGS");
    }
    let windows = std::env::var_os("SYSTEMROOT").unwrap_or_else(|| r"C:\Windows".into());
    let msiexec = Path::new(&windows).join(r"System32\msiexec.exe");
    let arguments = format!(
        r#"/i "{}" /passive /promptrestart AUTOLAUNCHAPP=True LAUNCHAPPARGS="""#,
        installer.display()
    );
    open(&msiexec, &arguments)
}

/// ShellExecute rather than a plain spawn: it lets Windows ask for
/// elevation when the installer needs it.
fn open(program: &Path, arguments: &str) -> Result<(), String> {
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (verb, file, arguments) = (
        wide("open"),
        wide(&program.to_string_lossy()),
        wide(arguments),
    );
    let answer = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            arguments.as_ptr(),
            std::ptr::null(),
            SW_SHOW,
        )
    };
    // Per the Win32 docs: anything above 32 means it started.
    if answer as usize > 32 {
        Ok(())
    } else {
        Err(format!(
            "{} didn't start (code {})",
            program.display(),
            answer as usize
        ))
    }
}
