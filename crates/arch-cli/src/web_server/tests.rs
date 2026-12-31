use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use axum::body::Body;
use axum::routing::get;

use super::*;
use client::{PATIENCE, Reply, connect};

#[path = "../../tests/support/client.rs"]
#[allow(dead_code)]
mod client;

#[derive(RustEmbed)]
#[folder = "tests/fixtures/ui/"]
struct Fixture;

#[derive(RustEmbed)]
#[folder = "tests/fixtures/no-such-folder/"]
#[allow_missing = true]
struct Missing;

/// The files in `A` as the server serves them, without the API.
fn files<A: RustEmbed + 'static>() -> Router {
    guarded(Router::new().fallback(asset::<A>), LocalOrigin::new(PORT))
}

/// What a browser sends when a person follows a link.
const A_PAGE: (&str, &str) = ("Accept", "text/html,application/xhtml+xml,*/*;q=0.8");

/// Serves `router` on 127.0.0.1 and sends it one request over a plain TCP connection.
async fn request(router: Router, method: &str, path: &str, headers: &[(&str, &str)]) -> Reply {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await });
    let (method, path) = (method.to_owned(), path.to_owned());
    let owned = |(name, value): &(&str, &str)| (name.to_string(), value.to_string());
    let headers: Vec<_> = headers.iter().map(owned).collect();
    tokio::task::spawn_blocking(move || {
        let headers: Vec<_> = headers.iter().map(|(n, v)| (&**n, &**v)).collect();
        client::request(address, &method, &path, &headers)
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn root_serves_index_html() {
    let reply = request(files::<Fixture>(), "GET", "/", &[]).await;

    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("content-type"), Some("text/html"));
    assert_eq!(reply.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(
        reply.body,
        std::fs::read("tests/fixtures/ui/index.html").unwrap()
    );
}

#[tokio::test]
async fn asset_is_served_with_its_content_type() {
    let script = request(files::<Fixture>(), "GET", "/assets/app.js", &[]).await;
    let style = request(files::<Fixture>(), "GET", "/assets/app.css", &[]).await;

    assert_eq!(script.status, 200);
    assert_eq!(script.header("content-type"), Some("text/javascript"));
    assert_eq!(script.body, b"console.log(\"fixture\");\n");
    assert_eq!(style.status, 200);
    assert_eq!(style.header("content-type"), Some("text/css"));
}

#[tokio::test]
async fn the_app_page_answers_a_browser() {
    let page = std::fs::read("tests/fixtures/ui/index.html").unwrap();
    for path in ["/group/sys", "/no-such-page?ref=main"] {
        let reply = request(files::<Fixture>(), "GET", path, &[A_PAGE]).await;

        assert_eq!(reply.status, 200, "{path}");
        assert_eq!(reply.header("content-type"), Some("text/html"));
        assert_eq!(reply.body, page);
    }
}

#[tokio::test]
async fn a_missing_file_is_404() {
    let page = [A_PAGE];
    for (path, headers) in [
        ("/missing.js", &[][..]),
        ("/assets/missing.js", &[]),
        ("/assets/missing.js", &page),
    ] {
        let reply = request(files::<Fixture>(), "GET", path, headers).await;

        assert_eq!(reply.status, 404, "{path}");
        assert!(reply.body.is_empty());
    }
}

#[tokio::test]
async fn cache_headers() {
    for (path, expected) in [
        ("/assets/app.js", "public, max-age=31536000, immutable"),
        ("/assets/missing.js", "no-cache"),
        ("/", "no-cache"),
        ("/some/page", "no-cache"),
    ] {
        let reply = request(files::<Fixture>(), "GET", path, &[A_PAGE]).await;

        assert_eq!(reply.header("cache-control"), Some(expected), "{path}");
    }
}

#[tokio::test]
async fn cannot_be_framed() {
    for path in ["/", "/some/page", "/assets/app.js"] {
        let reply = request(files::<Fixture>(), "GET", path, &[A_PAGE]).await;

        let policy = reply.header("content-security-policy");
        assert_eq!(policy, Some("frame-ancestors 'none'"), "{path}");
    }
}

#[tokio::test]
async fn parent_paths_are_not_found() {
    // tests/fixtures/outside.txt exists beside the served folder.
    for path in [
        "/../outside.txt",
        "/..%2foutside.txt",
        "/assets/../../outside.txt",
    ] {
        let reply = request(files::<Fixture>(), "GET", path, &[]).await;
        let to_a_browser = request(files::<Fixture>(), "GET", path, &[A_PAGE]).await;

        assert_eq!(reply.status, 404, "{path}");
        for reply in [reply, to_a_browser] {
            assert!(
                !reply.text().contains("SENTINEL"),
                "{path} served a file outside the folder"
            );
        }
    }
}

/// Debug builds read the folder from disk, and rust-embed's own check lets a symlink
/// through, so the handler must refuse these paths itself.
#[cfg(unix)]
#[tokio::test]
async fn paths_to_a_symlink_outside_the_folder_are_not_found() {
    let dir = std::env::temp_dir().join(format!("arch-lens-web-link-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let link = dir.join("link.txt");
    let outside = std::fs::canonicalize("tests/fixtures/outside.txt").unwrap();
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    let link = std::fs::canonicalize(&dir).unwrap().join("link.txt");
    let link = link.to_str().unwrap();

    let folder = std::fs::canonicalize("tests/fixtures/ui").unwrap();
    let up = "../".repeat(folder.components().count());
    let relative = format!("/{up}{}", link.trim_start_matches('/'));
    let backslashed = relative.replace('/', "\\").replacen('\\', "/", 1);
    for path in [format!("/{link}"), relative, backslashed] {
        for headers in [&[][..], &[A_PAGE]] {
            let reply = request(files::<Fixture>(), "GET", &path, headers).await;

            assert_eq!(reply.status, 404, "{path}");
            assert!(
                !reply.text().contains("SENTINEL"),
                "{path} served a file outside the folder"
            );
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn root_without_index_is_503() {
    for path in ["/", "/some/page"] {
        let reply = request(files::<Missing>(), "GET", path, &[A_PAGE]).await;

        assert_eq!(reply.status, 503);
        assert_eq!(reply.body, NOT_BUILT.as_bytes());
    }
}

#[tokio::test]
async fn head_has_no_body_and_post_is_rejected() {
    let head = request(files::<Fixture>(), "HEAD", "/", &[]).await;
    let post = request(files::<Fixture>(), "POST", "/", &[]).await;

    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());
    assert_eq!(post.status, 405);
    assert_eq!(post.header("allow"), Some("GET, HEAD"));
}

/// An empty repository in a folder of its own.
fn repository(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("arch-lens-web-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let init = Command::new("git")
        .args(["init", "-q", "--object-format=sha1"])
        .arg(&dir)
        .status();
    assert!(init.unwrap().success());
    dir
}

/// The API on the repository in `dir`, with its queue full until something is sent or the sender is
/// dropped.
async fn full(dir: &Path) -> (Router, Sender<()>) {
    let reader = RepoScope::open(dir).unwrap().reader().handle();
    let screens = Arc::new(Worker::start("test", 1, reader).unwrap());
    let (release, held) = channel::<()>();
    let (begun, has_begun) = oneshot::channel();
    let worker = screens.clone();
    tokio::spawn(async move {
        let work = move |_: &mut _| {
            let _ = begun.send(());
            let _ = held.recv_timeout(PATIENCE);
        };
        worker.ask(work).await
    });
    has_begun.await.unwrap();
    let worker = screens.clone();
    let (queued, is_queued) = oneshot::channel();
    tokio::spawn(async move {
        let mut waits = pin!(worker.ask(|_| ()));
        let _ = tokio::time::timeout(Duration::ZERO, &mut waits).await;
        let _ = queued.send(());
        waits.await
    });
    is_queued.await.unwrap();
    let router = router::<Fixture>(Api { screens }, LocalOrigin::new(PORT));
    (router, release)
}

/// The port the API believes to be at. The tests connect to another one and say this one.
const PORT: u16 = 7317;

/// Goes through every route with what a page on another site can send. The queue is full, so a request
/// that got as far as its route would be told `busy`: what is refused has cost no work.
#[tokio::test]
async fn every_route_is_guarded() {
    let dir = repository("guard");
    let (router, _release) = full(&dir).await;
    let own = ("Host", "127.0.0.1:7317");
    let page = ("Origin", "http://127.0.0.1:7317");
    let foreign: &[&[(&str, &str)]] = &[
        &[("Host", "evil.example:7317")],
        &[("Host", "evil.example")],
        &[("Host", "127.0.0.1")],
        &[("Host", "127.0.0.1:80")],
        &[("Host", "localhost.:7317")],
        &[("Host", "")],
        &[own, ("Origin", "null")],
        &[own, ("Origin", "http://evil.example")],
        &[own, ("Origin", "https://127.0.0.1:7317")],
        &[own, ("Origin", "http://127.0.0.1:1234")],
        &[own, ("Sec-Fetch-Site", "cross-site")],
        &[own, ("Sec-Fetch-Site", "same-site")],
        &[own, page, ("Sec-Fetch-Site", "cross-site")],
    ];
    let mut paths: Vec<&str> = routes::ROUTES.iter().map(|(path, _)| *path).collect();
    assert!(!paths.is_empty());
    for path in &paths {
        let reply = request(router.clone(), "GET", path, &[own]).await;
        assert!(![403, 404].contains(&reply.status), "{path} is there");
    }
    paths.extend(["/api", "/api/", "/api/no-such-route"]);
    for path in paths {
        for method in ["GET", "HEAD", "POST", "OPTIONS"] {
            for headers in foreign {
                let reply = request(router.clone(), method, path, headers).await;

                assert_eq!(reply.status, 403, "{method} {path} {headers:?}");
                assert_eq!(reply.header("cache-control"), Some("no-store"));
                assert_eq!(reply.header("access-control-allow-origin"), None);
            }
        }
        let reply = request(router.clone(), "POST", path, &[own]).await;
        assert_eq!(reply.status, 403, "POST {path} without an origin");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A route that is not in the table is guarded too.
#[tokio::test]
async fn a_route_outside_the_table_is_guarded_too() {
    let router = Router::new().route("/api/new", get(async || "secret"));
    let router = guarded(router, LocalOrigin::new(PORT));
    let own = [("Host", "127.0.0.1:7317")];
    let foreign = [own[0], ("Sec-Fetch-Site", "cross-site")];

    let reply = request(router.clone(), "GET", "/api/new", &own).await;
    assert_eq!(reply.text(), "secret");
    let reply = request(router, "GET", "/api/new", &foreign).await;
    assert_eq!(reply.status, 403);
}

#[tokio::test]
async fn a_busy_server_says_when_to_ask_again() {
    let dir = repository("busy");
    let (router, release) = full(&dir).await;
    let own = [("Host", "localhost:7317")];
    let reply = request(router.clone(), "GET", "/api/refs", &own).await;

    assert_eq!(reply.status, 503);
    assert_eq!(reply.header("retry-after"), Some("1"));
    assert!(
        reply.text().contains(r#""code":"busy""#),
        "{}",
        reply.text()
    );

    drop(release);
    let start = Instant::now();
    while request(router.clone(), "GET", "/api/refs", &own)
        .await
        .status
        == 503
    {
        assert!(start.elapsed() < PATIENCE, "it stays busy");
    }
    let reply = request(router, "GET", "/api/refs", &own).await;
    assert_eq!(reply.status, 200);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// More than the system keeps for a client that does not read.
const LARGE: usize = 32 << 20;

/// A server on a thread of its own that was asked for a [`LARGE`] answer, of which only the first
/// byte was read.
struct Sending {
    client: TcpStream,
    /// Tells the server to stop.
    stop: tokio::sync::mpsc::UnboundedSender<()>,
    ended: Receiver<io::Result<()>>,
}

impl Sending {
    fn start(last_answers: Duration) -> Sending {
        let (stop, mut stopped) = tokio::sync::mpsc::unbounded_channel();
        let (at, address) = channel();
        let (end, ended) = channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            end.send(runtime.block_on(async {
                let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
                at.send(listener.local_addr()?).unwrap();
                let answer = async || Body::from(vec![b'a'; LARGE]);
                let stop = async || {
                    stopped.recv().await;
                };
                let router = Router::new().route("/", get(answer));
                run(listener, router, stop, last_answers).await
            }))
        });
        let mut client = connect(address.recv_timeout(PATIENCE).unwrap());
        write!(client, "GET / HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        client.read_exact(&mut [0]).unwrap();
        Sending {
            client,
            stop,
            ended,
        }
    }

    /// Waits until the server has ended.
    fn end(&self) {
        let ended = self.ended.recv_timeout(PATIENCE);
        ended.expect("the server ends").unwrap();
    }
}

#[test]
fn an_answer_that_is_being_sent_arrives_whole() {
    let mut sending = Sending::start(PATIENCE);
    sending.stop.send(()).unwrap();
    let mut rest = Vec::new();
    sending.client.read_to_end(&mut rest).unwrap();

    assert!(rest.ends_with(&vec![b'a'; LARGE]));
    sending.end();
}

#[test]
fn a_client_that_does_not_read_is_not_waited_for() {
    let sending = Sending::start(Duration::from_millis(50));
    sending.stop.send(()).unwrap();

    sending.end();
}

#[test]
fn a_second_stop_ends_at_once() {
    let sending = Sending::start(PATIENCE * 10);
    sending.stop.send(()).unwrap();
    sending.stop.send(()).unwrap();

    sending.end();
}
