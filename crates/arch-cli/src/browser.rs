//! Opens the user's browser.

use std::process::{Command, Stdio};
use std::thread;

/// The system's own way to open a URL.
const OPENER: &str = if cfg!(target_os = "macos") {
    "open"
} else {
    "xdg-open"
};

/// Opens `url` in the user's browser and returns at once. When that fails, a line on stderr says so.
pub fn open(url: &str) {
    let mut command = Command::new(OPENER);
    command
        .arg(url)
        // Not in the repository, which would then be in use for as long as the browser runs.
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Ctrl-C in the terminal is for the server, not for a browser that this started.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let failed = |why: String| {
        arch_cli::warn(&format!(
            "could not open the browser ({why}); open the address above yourself"
        ));
    };
    match command.spawn() {
        // `xdg-open` can run until the browser is closed.
        Ok(mut child) => drop(thread::spawn(move || match child.wait() {
            Ok(status) if status.success() => {}
            Ok(status) => failed(format!("{OPENER}: {status}")),
            Err(error) => failed(format!("{OPENER}: {error}")),
        })),
        Err(error) => failed(format!("{OPENER}: {error}")),
    }
}
