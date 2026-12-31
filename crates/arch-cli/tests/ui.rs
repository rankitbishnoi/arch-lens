//! `arch-lens ui` as a person runs it: options, the browser, and how it ends.

#![cfg(unix)]

mod support;

use std::io::Write as _;
use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process};
use support::client::{PATIENCE, connect};
use support::server::{OPENER, Server, serve, ui};
use support::{fresh, git, repository};

#[test]
fn ui_prints_a_loopback_url_and_answers() {
    let server = serve(&repository("ui-url", &["A.java"]));

    assert_eq!(server.address.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert_ne!(server.address.port(), 0);
    assert_eq!(server.get("/no-such-file.txt").status, 404);
}

#[test]
fn port_is_used() {
    let dir = repository("ui-port", &["A.java"]);
    // Another process can take the port that was free a moment ago, so more than one is tried.
    for _ in 0..20 {
        let free = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        match Server::start(&mut ui(&dir, &["--no-open", "--port", &port.to_string()])) {
            Ok(server) => return assert_eq!(server.address.port(), port),
            Err((_, said)) => assert!(said.contains("is in use"), "{said}"),
        }
    }
    panic!("no port stayed free");
}

#[test]
fn a_busy_port_is_named() {
    let dir = repository("ui-busy-port", &["A.java"]);
    let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = taken.local_addr().unwrap().port();

    assert_eq!(
        refused(&dir, &port.to_string()),
        format!(
            "error: port {port} is in use; stop the other arch-lens ui, or choose another with --port"
        )
    );
}

/// What `arch-lens ui` says when it does not start.
fn refused(dir: &Path, port: &str) -> String {
    match Server::start(&mut ui(dir, &["--no-open", "--port", port])) {
        Ok(server) => panic!("it serves at {}", server.address),
        Err((code, said)) => {
            assert_eq!(code, Some(1), "{said}");
            said
        }
    }
}

#[test]
fn only_a_repository_with_a_working_tree_is_served() {
    // Outside the build folder, which is in a repository.
    let outside = std::env::temp_dir().join(format!("arch-lens-ui-{}", std::process::id()));
    std::fs::create_dir_all(&outside).unwrap();
    let bare = fresh("ui-bare");
    git(&bare, &["init", "-q", "--bare"]);
    assert_eq!(
        refused(&outside, "0"),
        "error: not in a git repository; start arch-lens ui inside one"
    );
    assert!(refused(&bare, "0").contains("has no working tree"));
    std::fs::remove_dir(&outside).unwrap();
}

#[test]
fn opens_the_browser() {
    let dir = repository("ui-browser", &["A.java"]);
    let opened = dir.with_file_name("opened");
    let mut command = ui(&dir, &["--port", "0"]);
    let server = Server::start(command.env("PATH", OPENER).env("OPENED", &opened)).unwrap();

    let start = Instant::now();
    while !opened.exists() {
        assert!(start.elapsed() < PATIENCE, "nothing was opened");
        std::thread::sleep(Duration::from_millis(5));
    }
    let url = std::fs::read_to_string(&opened).unwrap();
    assert_eq!(url, format!("http://{}/\n", server.address));
}

/// Without an opener on the `PATH`, every try to open the browser leaves a line on stderr.
#[test]
fn no_open_does_not_try() {
    let dir = repository("ui-no-open", &["A.java"]);
    let said = |args: &[&str]| {
        let mut server = Server::start(&mut ui(&dir, args)).unwrap();
        assert_eq!(
            server.get("/api/refs").status,
            200,
            "it goes on without one"
        );
        end(&server, Signal::TERM);
        server.stopped().1
    };

    assert!(said(&["--port", "0"]).contains("could not open the browser"));
    assert!(!said(&["--port", "0", "--no-open"]).contains("browser"));
}

#[test]
fn a_browser_that_fails_does_not_stop_the_server() {
    let dir = repository("ui-browser-fails", &["A.java"]);
    let mut command = ui(&dir, &["--port", "0"]);
    let server = Server::start(command.env("PATH", OPENER).env("OPENER_STATUS", "3")).unwrap();

    while !server.next_error().contains("could not open the browser") {}
    assert_eq!(server.get("/api/refs").status, 200);
}

/// Such as when the terminal's window was closed, or `2>&1 | head -1`.
#[test]
fn a_warning_that_nobody_can_read_does_not_stop_the_server() {
    let dir = repository("ui-closed-stderr", &["A.java"]);
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    // There is no opener, so it warns.
    let server = Server::start(ui(&dir, &["--port", "0"]).stderr(writer)).unwrap();

    assert_eq!(server.get("/api/refs").status, 200);
}

fn end(server: &Server, signal: Signal) {
    kill_process(Pid::from_raw(server.pid()).unwrap(), signal).unwrap();
}

#[test]
fn stops_on_a_signal() {
    let dir = repository("ui-signal", &["A.java"]);
    for signal in [Signal::INT, Signal::TERM] {
        let mut server = serve(&dir);
        assert_eq!(server.get("/api/refs").status, 200);
        // One that says nothing, and one that never ends its request.
        let _silent = connect(server.address);
        let mut half = connect(server.address);
        write!(half, "GET /api/refs HTTP/1.1\r\nHost: ").unwrap();
        let told = Instant::now();
        end(&server, signal);

        assert_eq!(server.stopped().0.code(), Some(0), "{signal:?}");
        // 3 s, and time for a slow machine.
        assert!(told.elapsed() < Duration::from_secs(30), "{signal:?}");
    }
}

#[test]
fn help_lists_ui() {
    let output = Command::new(env!("CARGO_BIN_EXE_arch-lens"))
        .arg("--help")
        .output()
        .expect("the arch-lens binary runs");

    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(
        help.lines()
            .any(|line| line.trim_start().starts_with("ui ")),
        "{help}"
    );
}
