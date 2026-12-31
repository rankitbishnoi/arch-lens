//! The built UI, from inside the binary.

use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use rust_embed::{EmbeddedFile, RustEmbed};

/// The built UI. Release builds embed `ui/dist`; debug builds read it from disk at run time.
/// A checkout without a UI build still compiles, and then serves [`NOT_BUILT`].
#[derive(RustEmbed)]
#[folder = "../../ui/dist/"]
#[allow_missing = true]
pub struct Dist;

/// The answer to a request for the app's page when no UI was built into the binary.
pub const NOT_BUILT: &str = "the UI is not built into this binary: run make\n";

/// The app's page.
const PAGE: &str = "index.html";

/// How long a browser may keep a file whose name changes with its content: a year, the longest
/// there is.
const FOR_GOOD: &str = "public, max-age=31536000, immutable";

/// Every path is looked up in `A`, with `/` meaning the app's page. A path that names no file gives
/// that page too when a browser asks for a page, since the app has URLs of its own. Not so under
/// `/assets/`, where a file that is not there is missing.
pub async fn asset<A: RustEmbed>(method: Method, uri: Uri, headers: HeaderMap) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET, HEAD")],
        )
            .into_response();
    }
    // The path is used as sent, not percent-decoded: no file the build writes needs decoding.
    let path = match uri.path() {
        "/" => PAGE,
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
    let hashed = path.starts_with("assets/");
    let wants_page = headers
        .get(header::ACCEPT)
        .is_some_and(|accept| accept.as_bytes().windows(9).any(|w| w == b"text/html"));
    match A::get(path) {
        Some(file) if hashed => {
            ([(header::CACHE_CONTROL, FOR_GOOD)], content(file)).into_response()
        }
        Some(file) => content(file),
        None if path == PAGE || (wants_page && !hashed) => match A::get(PAGE) {
            Some(page) => content(page),
            None => (StatusCode::SERVICE_UNAVAILABLE, NOT_BUILT).into_response(),
        },
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn content(file: EmbeddedFile) -> Response {
    let kind = file.metadata.mimetype().to_owned();
    ([(header::CONTENT_TYPE, kind)], file.data).into_response()
}
