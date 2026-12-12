use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

/// Kills the server when the test ends, whether it passed or not.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Starts `arch-lens ui` and returns it with the address from its first stdout line.
fn start_ui() -> (Server, SocketAddr) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_arch-lens"))
        .arg("ui")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("the arch-lens binary runs");
    let stdout = child.stdout.take().unwrap();
    let server = Server(child);

    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stdout).read_line(&mut line);
        let _ = send.send(line);
    });
    let line = receive
        .recv_timeout(Duration::from_secs(10))
        .expect("arch-lens ui printed its URL within 10 s");

    let address = line
        .trim_end()
        .strip_prefix("http://")
        .and_then(|rest| rest.strip_suffix('/'))
        .unwrap_or_else(|| panic!("not a URL line: {line:?}"))
        .parse::<SocketAddr>()
        .unwrap_or_else(|e| panic!("not an address in {line:?}: {e}"));
    (server, address)
}

/// Sends one GET request and returns the status line.
fn status_line(address: SocketAddr, path: &str) -> String {
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(5)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).unwrap();
    let response = String::from_utf8_lossy(&response);
    response.lines().next().unwrap_or_default().to_owned()
}

#[test]
fn ui_prints_a_loopback_url_and_answers() {
    let (_server, address) = start_ui();

    assert_eq!(address.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert_ne!(address.port(), 0);
    assert_eq!(
        status_line(address, "/no-such-file.txt"),
        "HTTP/1.1 404 Not Found"
    );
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
