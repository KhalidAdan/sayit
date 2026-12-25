//! One sayit per session, claimed as a name on the session bus. The name,
//! path and method are the ones every earlier sayit used, so this build and
//! a still-running older one see each other.

use crate::platform::Platform;
use crate::App;
use std::sync::OnceLock;
use zbus::blocking::{connection::Builder, Connection};

const NAME: &str = "dev.khalid.sayit.SingleInstance";
const PATH: &str = "/dev/khalid/sayit/SingleInstance";
const INTERFACE: &str = "org.SingleInstance.DBus";

/// The claim lasts as long as this connection does.
static CLAIM: OnceLock<Connection> = OnceLock::new();
/// Who answers when someone launches sayit again.
static APP: OnceLock<App> = OnceLock::new();

struct Launches;

#[zbus::interface(name = "org.SingleInstance.DBus")]
impl Launches {
    /// Another sayit was launched and is about to exit: say why.
    fn execute_callback(&self, _arguments: Vec<String>, _directory: String) {
        let Some(app) = APP.get() else { return };
        if crate::setup::required() {
            crate::ui::setup::open(app);
        } else {
            app.platform.set_tray_status("already running");
        }
    }
}

/// False when another sayit holds the name; it has been told. No session
/// bus means nobody to race, so that counts as ours.
pub(super) fn acquire() -> bool {
    match claim() {
        Ok(connection) => {
            let _ = CLAIM.set(connection);
            true
        }
        Err(zbus::Error::NameTaken) => {
            let _ = tell_the_other();
            false
        }
        Err(e) => {
            eprintln!("[sayit] no single-instance check: {e}");
            true
        }
    }
}

/// From here on, answer second launches.
pub(super) fn listen(app: &App) {
    let _ = APP.set(app.clone());
}

fn claim() -> zbus::Result<Connection> {
    Builder::session()?
        .name(NAME)?
        .replace_existing_names(false)
        .allow_name_replacements(false)
        .serve_at(PATH, Launches)?
        .build()
}

fn tell_the_other() -> zbus::Result<()> {
    let arguments: Vec<String> = std::env::args().collect();
    let directory = std::env::current_dir().unwrap_or_default();
    Connection::session()?.call_method(
        Some(NAME),
        PATH,
        Some(INTERFACE),
        "ExecuteCallback",
        &(arguments, directory.to_string_lossy().as_ref()),
    )?;
    Ok(())
}
