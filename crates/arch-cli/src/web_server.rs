//! The local web server behind `arch-lens ui`. For now it serves the UI bundled into the
//! binary and nothing else.

use std::io::{self, Write};
use std::net::Ipv4Addr;

use axum::Router;
use axum::http::{Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;

/// The built UI. Release builds embed `ui/dist`; debug builds read it from disk at run time.
/// A checkout without a UI build still compiles, and then serves [`NOT_BUILT`].
#[derive(RustEmbed)]
#[folder = "../../ui/dist/"]
#[allow_missing = true]
struct Dist;

/// The answer to `/` when no UI was built into the binary.
const NOT_BUILT: &str = "the UI is not built into this binary: run make\n";

/// Serves the UI on 127.0.0.1, on a port the OS picks, until the process is stopped.
/// The first line on stdout is the URL.
pub fn serve() -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let address = listener.local_addr()?;
        if Dist::get("index.html").is_none() {
            eprint!("warning: {NOT_BUILT}");
        }
        {
            let mut stdout = io::stdout().lock();
            writeln!(stdout, "http://{address}/")?;
            stdout.flush()?;
        }
        axum::serve(listener, router::<Dist>()).await
    })
}

/// Every path is looked up in `A`, with `/` meaning `index.html`.
fn router<A: RustEmbed + 'static>() -> Router {
    Router::new().fallback(asset::<A>)
}

async fn asset<A: RustEmbed>(method: Method, uri: Uri) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET, HEAD")],
        )
            .into_response();
    }
    // The path is used as sent, not percent-decoded: no file the build writes needs decoding.
    let path = match uri.path() {
        "/" => "index.html",
        path => path.strip_prefix('/').unwrap_or(path),
    };
    // Debug builds read the folder from disk, and rust-embed would follow an absolute path
    // (`//etc/...`) or a `..` chain to a symlink outside it. No built file needs these.
    if path
        .split('/')
        .any(|segment| matches!(segment, "" | "." | "..") || segment.contains(['\\', ':']))
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    match A::get(path) {
        Some(file) => (
            [
                (header::CONTENT_TYPE, file.metadata.mimetype().to_owned()),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
            ],
            file.data,
        )
            .into_response(),
        None if path == "index.html" => {
            (StatusCode::SERVICE_UNAVAILABLE, NOT_BUILT).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;

    use super::*;

    #[derive(RustEmbed)]
    #[folder = "tests/fixtures/ui/"]
    struct Fixture;

    #[derive(RustEmbed)]
    #[folder = "tests/fixtures/no-such-folder/"]
    #[allow_missing = true]
    struct Missing;

    struct Reply {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    impl Reply {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        }
    }

    /// Serves `router` on 127.0.0.1 and sends it one request over a plain TCP connection.
    async fn request(router: Router, method: &str, path: &str) -> Reply {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await });
        let (method, path) = (method.to_owned(), path.to_owned());
        tokio::task::spawn_blocking(move || raw_request(address, &method, &path))
            .await
            .unwrap()
    }

    fn raw_request(address: SocketAddr, method: &str, path: &str) -> Reply {
        let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(5)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).unwrap();

        let split = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("a complete response head");
        let head = String::from_utf8(raw[..split].to_vec()).unwrap();
        let mut lines = head.split("\r\n");
        let status = lines.next().unwrap().split(' ').nth(1).unwrap();
        let headers = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(n, v)| (n.trim().to_owned(), v.trim().to_owned()))
            .collect();
        Reply {
            status: status.parse().unwrap(),
            headers,
            body: raw[split + 4..].to_vec(),
        }
    }

    #[tokio::test]
    async fn root_serves_index_html() {
        let reply = request(router::<Fixture>(), "GET", "/").await;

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
        let script = request(router::<Fixture>(), "GET", "/assets/app.js").await;
        let style = request(router::<Fixture>(), "GET", "/assets/app.css").await;

        assert_eq!(script.status, 200);
        assert_eq!(script.header("content-type"), Some("text/javascript"));
        assert_eq!(script.body, b"console.log(\"fixture\");\n");
        assert_eq!(style.status, 200);
        assert_eq!(style.header("content-type"), Some("text/css"));
    }

    #[tokio::test]
    async fn unknown_path_is_not_found() {
        let reply = request(router::<Fixture>(), "GET", "/assets/missing.js").await;

        assert_eq!(reply.status, 404);
        assert!(reply.body.is_empty());
    }

    #[tokio::test]
    async fn parent_paths_are_not_found() {
        // tests/fixtures/outside.txt exists beside the served folder.
        for path in [
            "/../outside.txt",
            "/..%2foutside.txt",
            "/assets/../../outside.txt",
        ] {
            let reply = request(router::<Fixture>(), "GET", path).await;

            assert_eq!(reply.status, 404, "{path}");
            assert!(
                !String::from_utf8_lossy(&reply.body).contains("SENTINEL"),
                "{path} served a file outside the folder"
            );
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
            let reply = request(router::<Fixture>(), "GET", &path).await;

            assert_eq!(reply.status, 404, "{path}");
            assert!(
                !String::from_utf8_lossy(&reply.body).contains("SENTINEL"),
                "{path} served a file outside the folder"
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn root_without_index_is_503() {
        let reply = request(router::<Missing>(), "GET", "/").await;

        assert_eq!(reply.status, 503);
        assert_eq!(reply.body, NOT_BUILT.as_bytes());
    }

    #[tokio::test]
    async fn head_has_no_body_and_post_is_rejected() {
        let head = request(router::<Fixture>(), "HEAD", "/").await;
        let post = request(router::<Fixture>(), "POST", "/").await;

        assert_eq!(head.status, 200);
        assert!(head.body.is_empty());
        assert_eq!(post.status, 405);
        assert_eq!(post.header("allow"), Some("GET, HEAD"));
    }
}
