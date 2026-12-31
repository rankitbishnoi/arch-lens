//! What the commands of `arch-lens` share. The binary is in `main.rs`.

pub mod service;
pub mod watcher;
pub mod web_server;

/// `text` for a terminal. It can hold names from a repository or a folder, which must not control the
/// terminal.
pub fn plain(text: &str) -> String {
    text.replace(char::is_control, "\u{fffd}")
}

/// Tells the person in the terminal that something went wrong and the command goes on. A terminal that
/// is gone must not end it, as `eprintln!` would.
pub fn warn(text: &str) {
    use std::io::Write as _;
    let _ = writeln!(std::io::stderr(), "warning: {}", plain(text));
}
