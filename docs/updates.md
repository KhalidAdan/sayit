# Updates — how sayit gets newer without going quiet

The rule: **an update must never leave sayit closed.** A dictation key that
is dead for half an hour because a dialog is waiting somewhere is worse than
one that stays a version behind.

Both operating systems read the same manifest,
`releases/latest/download/latest.json`, which `.github/workflows/release.yml`
publishes with every `v*` tag. The updater checks each download against the
public key in `tauri.conf.json` before anything uses it.

## Windows

```
startup ─ check ─ download + verify ─ save to %TEMP%\sayit-update\
                                         │
                       tray: "Update to v0.8.0 — restarts sayit"
                       status line: "… · v0.8.0 ready to install"
                                         │  (you pick it)
                    helper starts ─ installer starts ─ sayit exits
                                         │
           installer done, declined, or still running after 5 min (stopped)
                                         │
                       helper waits for sayit to be gone, starts it again
```

1. **Startup only checks and downloads.** If a newer version exists, sayit
   downloads the installer, verifies its signature, and saves it in
   `%TEMP%\sayit-update\`. Nothing is installed and nothing closes.
2. **The tray offers it.** A new item, *Update to vX — restarts sayit*,
   appears just under the status line, and the status line ends in
   *vX ready to install*. It stays on offer until it is picked.
3. **Picking it** starts a hidden PowerShell helper, then the installer, and
   then sayit exits so the installer can replace `sayit.exe`:
   - an MSI install runs `msiexec /i … /passive /norestart /l* installer.log`.
     The MSI installs for the whole machine, so Windows shows a **UAC**
     prompt (User Account Control, the "Do you want to allow this app to make
     changes?" box). You just clicked, so you are there to answer it;
   - an NSIS install runs `setup.exe /P /UPDATE`. It installs for the current
     user only, so there is no UAC prompt.
4. **The helper brings sayit back, whatever happened.** It waits for the
   installer to finish. If the installer is still running after **5 minutes**,
   that is a prompt nobody is answering, so the helper stops it. Then it waits
   for the old sayit to be gone and starts `sayit.exe` again: the new version
   if the install worked, the old one if it was declined, timed out, or failed.
   If the helper or the installer can't start at all, sayit doesn't exit; the
   status line says so and the update stays on offer.

Release builds have no console, so `[update]` log lines are only visible in a
dev run. The record that survives is in `%TEMP%\sayit-update\`:

| file | what it is |
|---|---|
| `sayit_<version>_x64.msi` or `…-setup.exe` | the verified installer |
| `installer.log` | msiexec's own log (MSI only) |
| `outcome.txt` | one line from the helper: the installer's exit code (or that it was stopped), and whether sayit started again |

The folder is replaced when the next update downloads. A dev or `cargo`
build never checks for updates: it has no installer of its own, and the
release MSI would install over the copy in `E:\sayit` instead of it.

Code: `src-tauri/src/platform/windows/update.rs` (check, stage, helper) and
`tray.rs` (the item).

### What tauri-plugin-updater 2.10 does on Windows

Read from the plugin's source (2.10.1, the version in `Cargo.lock`) and
`tauri-utils` 2.9.3, on 2026-12-07:

- **Which bundle it fetches.** The bundler rewrites a marker inside the exe
  to say how it was packaged (`__TAURI_BUNDLE_TYPE_VAR_MSI` or `…_NSS`;
  `E:\sayit\sayit.exe` carries the MSI one). `check()` looks in `latest.json`
  for `windows-x86_64-msi` or `windows-x86_64-nsis` to match, then falls back
  to plain `windows-x86_64`. tauri-action points that fallback at the MSI, so
  an unmarked exe (a dev build) would get the MSI too. An MSI install updates
  with the MSI, and an NSIS install updates with the setup `.exe`.
- **When it exits the app.** `install()` (and so `download_and_install()`)
  runs the `on_before_exit` hook, starts the installer with `ShellExecuteW`
  without checking whether that worked, and calls `std::process::exit(0)`
  straight away. It doesn't wait for UAC or for the installer, and Tauri's exit
  handlers don't run. On Windows it never returns `Ok`, so the old log line
  `[update] vX staged; takes effect next launch` could never print there.
- **`installMode`** (`plugins.updater.windows.installMode`):

  | mode | msiexec | NSIS |
  |---|---|---|
  | `passive` (default) | `/passive` | `/P /R` |
  | `basicUi` | `/qb+` | full installer UI |
  | `quiet` | `/quiet` (can't prompt, so a per-machine MSI fails without admin) | `/S /R` |

  An MSI also always gets `/promptrestart AUTOLAUNCHAPP=True LAUNCHAPPARGS=…`,
  and NSIS gets `/UPDATE /ARGS …`. No mode changes when the app exits.
  sayit now starts the installer itself (above), so this setting no longer
  applies.

### The incident this replaced (2026-12-07)

The old code called `download_and_install` at startup. When v0.7.0 shipped,
the copy at `E:\sayit` (installed from the MSI) downloaded the MSI, started
msiexec, and quit on the spot. Windows asked for UAC; nobody was there.
msiexec waited from 4:32 PM to 5:04 PM (MsiInstaller events 1040 and 1042),
gave up, and installed nothing. sayit stayed closed and dictation was dead
until someone relaunched it, which only started the same cycle again.

### Options weighed

| option | fixes | honest cost |
|---|---|---|
| **Per-user NSIS only** (stop shipping the MSI) | future updates need no UAC | Moving `E:\sayit` off the MSI isn't silent. The NSIS installer finds the MSI's uninstall entry and always runs `MsiExec /X{…}` first, even in update mode, and that uninstall needs UAC: the same unanswered prompt, once more. If it's declined, NSIS installs anyway, and two copies are registered to one folder. (`E:\sayit` already has an orphaned NSIS 0.3.1 entry from August.) A fresh per-user install defaults to `%LOCALAPPDATA%\sayit`, which is sayit's own Windows data folder. Updates would still install unattended at startup, and nothing would restart sayit if the installer failed. |
| **Download at startup, install from the tray** | the person who answers UAC is there | Updates wait for a click: a copy nobody clicks stays old. Every MSI update still asks for UAC. |
| **A helper that restarts sayit** | sayit always comes back | Needs PowerShell (built into Windows 10 and 11). If PowerShell can't start, sayit doesn't install. A 5-minute ceiling: stopping msiexec can leave its UAC prompt on screen, and answering it then does nothing. |

**Chosen: the tray install, with the helper as its safety net.** The helper
alone isn't enough: at startup nobody is there, so sayit would be down for
the whole 5 minutes, then come back and try again on every launch. NSIS-only
is still possible later. Shipped behind the tray item, it would make *Update*
prompt-free after a one-time migration that someone is there to answer.

### Not yet verified on a real install

No real update was triggered while building this. Before trusting it, run
the Windows update gate in `docs/test-plan.md` with a person at the keyboard.
Two open questions it answers: whether the UAC prompt comes to the front or
only flashes in the taskbar when the install starts from the tray, and how
the tray item looks.

The first update **to** this version still runs the installed copy's old
code, which installs at startup. Install that one by hand, or be at the
keyboard when sayit next starts after the release.

## Linux

sayit downloads the signed standalone binary, starts it once with
`--update-probe`, and swaps it in beside the running one. The running
process keeps the old file until it exits, so nothing closes: the new
version runs from the next launch, and the status line says *vX ready on
restart*. A new binary that never reaches a healthy startup is rolled back to
`.sayit.previous` on the launch after (`src-tauri/src/platform/linux/update.rs`).
Dev builds don't update.
