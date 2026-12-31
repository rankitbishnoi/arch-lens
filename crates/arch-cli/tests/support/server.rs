//! `arch-lens ui` as a process of its own. Its `PATH` never has the system's opener on it, so no test
//! can open a real browser.

use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::Instant;

use super::client::{PATIENCE, Reply, request};

/// The folder with the stand-ins for `open` and `xdg-open`.
pub const OPENER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/opener");

pub struct Server {
    child: Child,
    /// Ends the server when this process is gone without having dropped it, as when it is killed.
    /// It waits for its input to end, which the system sees to.
    guard: Child,
    pub address: SocketAddr,
    errors: Receiver<String>,
}

/// `arch-lens ui` with `args`, in `dir`, with nothing on its `PATH`.
pub fn ui(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arch-lens"));
    command
        .arg("ui")
        .args(args)
        .current_dir(dir)
        .env("PATH", "/nonexistent")
        .env("HOME", dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

/// A server for `dir` on a free port that opens no browser.
pub fn serve(dir: &Path) -> Server {
    Server::start(&mut ui(dir, &["--port", "0", "--no-open"])).unwrap()
}

fn lines(from: impl std::io::Read + Send + 'static) -> Receiver<String> {
    let (send, receive) = channel();
    thread::spawn(move || {
        for line in BufReader::new(from).lines() {
            let Ok(line) = line else { break };
            if send.send(line).is_err() {
                break;
            }
        }
    });
    receive
}

impl Server {
    /// Starts `command` and waits for the URL. When it ends instead, returns its exit code and what
    /// it said.
    pub fn start(command: &mut Command) -> Result<Server, (Option<i32>, String)> {
        let mut child = command.spawn().expect("the arch-lens binary runs");
        let guard = Command::new("/bin/sh")
            .args([
                "-c",
                "read -r _; kill -9 \"$1\"",
                "sh",
                &child.id().to_string(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("a shell runs");
        let output = lines(child.stdout.take().unwrap());
        let errors = child.stderr.take().map_or_else(|| channel().1, lines);
        let mut server = Server {
            child,
            guard,
            address: SocketAddr::from(([0, 0, 0, 0], 0)),
            errors,
        };
        let Ok(line) = output.recv_timeout(PATIENCE) else {
            let (status, said) = server.stopped();
            return Err((status.code(), said));
        };
        let address = line
            .strip_prefix("http://")
            .and_then(|l| l.strip_suffix('/'));
        let address = address.and_then(|a| a.parse().ok());
        server.address = address.unwrap_or_else(|| panic!("not a URL: {line:?}"));
        Ok(server)
    }

    pub fn pid(&self) -> i32 {
        self.child.id().try_into().unwrap()
    }

    pub fn get(&self, path: &str) -> Reply {
        request(self.address, "GET", path, &[])
    }

    /// Waits for the next line on stderr.
    pub fn next_error(&self) -> String {
        let line = self.errors.recv_timeout(PATIENCE);
        line.expect("a line on stderr before the test runs out of patience")
    }

    /// Waits until the process has ended by itself; its exit status and the rest of stderr.
    pub fn stopped(&mut self) -> (ExitStatus, String) {
        let start = Instant::now();
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(start.elapsed() < PATIENCE, "the server did not end");
            thread::sleep(std::time::Duration::from_millis(5));
        };
        (status, self.errors.iter().collect::<Vec<_>>().join("\n"))
    }
}

/// Ends the process with the test, whether it passed or not.
impl Drop for Server {
    fn drop(&mut self) {
        // The guard first, so that it cannot end another process that got the same number.
        let _ = self.guard.kill();
        let _ = self.guard.wait();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
