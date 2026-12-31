//! The local web server behind `arch-lens ui`: the UI bundled into the binary, and the API that it
//! asks.
//!
//! It listens on 127.0.0.1 only. One thread talks to the clients and never reads the repository;
//! a [`Worker`] works out the answers, one at a time.

mod assets;
mod guard;
mod routes;

use std::fmt;
use std::io;
use std::net::Ipv4Addr;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use arch_core::scope::{LocalOrigin, RepoScope};
use axum::Router;
use axum::extract::Request;
use axum::http::{HeaderValue, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use rust_embed::RustEmbed;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::oneshot;

use crate::service::Worker;
use assets::{Dist, NOT_BUILT, asset};
use guard::guard;
use routes::Api;

/// How many requests for the canvas wait while one is worked on. More are told to try again.
const WAITING_SCREENS: usize = 16;

/// How long the answers that are being sent may still take once the server is told to stop. Without
/// a limit, a client that does not read would keep it running.
const LAST_ANSWERS: Duration = Duration::from_secs(3);

/// Why the server did not start.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The port cannot be used.
    Port {
        /// The port asked for.
        port: u16,
        /// Why not.
        source: io::Error,
    },
    /// Anything else, such as no thread for the answers.
    Io(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Port { port, source } if source.kind() == io::ErrorKind::AddrInUse => write!(
                f,
                "port {port} is in use; stop the other arch-lens ui, or choose another with --port"
            ),
            Error::Port { port, source } => write!(f, "cannot listen on port {port}: {source}"),
            Error::Io(source) => write!(f, "cannot start the UI server: {source}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Port { source, .. } | Error::Io(source) => Some(source),
        }
    }
}

impl From<io::Error> for Error {
    fn from(source: io::Error) -> Self {
        Error::Io(source)
    }
}

/// Serves the UI and the repository in `scope` on 127.0.0.1 at `port`, or at a free port for 0, and
/// calls `started` with the URL once clients can connect. Returns when the process is told to stop
/// (Ctrl-C or SIGTERM): after the answers that are being sent, or after 3 s, or at once when told
/// again.
pub fn serve(
    scope: &RepoScope,
    port: u16,
    started: impl FnOnce(&str) -> io::Result<()>,
) -> Result<(), Error> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        // Before anyone can know of the server, so that no signal finds it unprepared.
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;
        let stop = async || {
            tokio::select! {
                _ = interrupt.recv() => {}
                _ = terminate.recv() => {}
            }
        };
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .await
            .map_err(|source| Error::Port { port, source })?;
        let address = listener.local_addr()?;
        let reader = scope.reader().handle();
        let api = Api {
            screens: Arc::new(Worker::start("arch-lens-screens", WAITING_SCREENS, reader)?),
        };
        if Dist::get("index.html").is_none() {
            crate::warn(NOT_BUILT.trim_end());
        }
        started(&format!("http://{address}/"))?;
        let router = router::<Dist>(api, LocalOrigin::new(address.port()));
        Ok(run(listener, router, stop, LAST_ANSWERS).await?)
    })
}

/// Serves `router` until `stop` returns, and what is left to send after that until it returns
/// again, for at most `last_answers`.
async fn run(
    listener: TcpListener,
    router: Router,
    mut stop: impl AsyncFnMut(),
    last_answers: Duration,
) -> io::Result<()> {
    let (stopping, stopped) = oneshot::channel::<()>();
    let server = axum::serve(listener, router).with_graceful_shutdown(async {
        let _ = stopped.await;
    });
    let mut server = pin!(server.into_future());
    tokio::select! {
        ended = &mut server => return ended,
        () = stop() => {}
    }
    drop(stopping);
    tokio::select! {
        ended = &mut server => ended,
        () = stop() => Ok(()),
        () = tokio::time::sleep(last_answers) => Ok(()),
    }
}

/// The API, and for every other path the files in `A`.
fn router<A: RustEmbed + 'static>(api: Api, origin: LocalOrigin) -> Router {
    guarded(routes::router(api).fallback(asset::<A>), origin)
}

/// Puts the guard and the headers in front of everything in `router`. A route added to what this
/// returns is not guarded: add it before.
fn guarded(router: Router, origin: LocalOrigin) -> Router {
    router
        .layer(middleware::from_fn_with_state(origin, guard))
        .layer(middleware::from_fn(headers))
}

/// Sets what every answer has.
async fn headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    let mut set = |name, value| headers.insert(name, HeaderValue::from_static(value));
    set(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    // No other site may show the app in a frame and have its buttons clicked.
    set(header::CONTENT_SECURITY_POLICY, "frame-ancestors 'none'");
    // A connection that is kept open and not used takes one of the files that the process may have
    // open, of which macOS allows 256, and a page on another site can make a browser open many.
    set(header::CONNECTION, "close");
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-cache"));
    response
}

#[cfg(test)]
mod tests;
