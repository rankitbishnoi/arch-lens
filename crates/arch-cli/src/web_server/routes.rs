//! The routes of the API.

use std::sync::Arc;

use arch_core::git_reader::ReaderHandle;
use axum::Router;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, any, get};
use serde::{Deserialize, Serialize};

use crate::service::{self, ApiError, ErrorAnswer, ErrorCode, NoAnswer, Worker};

/// What the routes answer from.
#[derive(Clone)]
pub struct Api {
    /// Answers what the canvas shows.
    pub screens: Arc<Worker<ReaderHandle>>,
}

type Route = fn() -> MethodRouter<Api>;

/// Every route, so that a test can go through all of them.
pub(super) const ROUTES: &[(&str, Route)] = &[("/api/refs", || get(refs))];

/// Everything under `/api`, without the guard.
pub fn router(api: Api) -> Router {
    let mut router = Router::new();
    for (path, route) in ROUTES {
        router = router.route(path, route());
    }
    router = router.method_not_allowed_fallback(async || {
        refusal(ErrorCode::MethodNotAllowed, "this route has another method")
    });
    for path in ["/api", "/api/", "/api/{*rest}"] {
        let unknown = any(async || refusal(ErrorCode::NotFound, "there is no such route"));
        router = router.route(path, unknown);
    }
    router.with_state(api)
}

/// The parameters of a route that has none.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoParameters {}

async fn refs(
    State(api): State<Api>,
    parameters: Result<Query<NoParameters>, QueryRejection>,
) -> Response {
    if parameters.is_err() {
        return refusal(ErrorCode::BadRequest, "this route takes no parameters");
    }
    api.answer(|reader| {
        service::refs(reader).map_err(|error| {
            crate::warn(&format!("reading the refs: {error}"));
            ApiError::new(
                ErrorCode::Internal,
                "the branches and tags could not be read; the terminal says why",
            )
        })
    })
    .await
}

impl Api {
    /// Works out an answer and its JSON on the screens' thread.
    async fn answer<T: Serialize>(
        &self,
        work: impl FnOnce(&mut ReaderHandle) -> Result<T, ApiError> + Send + 'static,
    ) -> Response {
        let work = |reader: &mut ReaderHandle| Ok(json(&work(reader)?));
        match self.screens.ask(work).await {
            Ok(Ok(body)) => with_body(StatusCode::OK, body),
            Ok(Err(error)) => failure(error),
            Err(NoAnswer::Busy) => {
                refusal(ErrorCode::Busy, "too many requests are waiting; try again")
            }
            Err(NoAnswer::Gone) => refusal(
                ErrorCode::Internal,
                "an earlier request failed; start arch-lens ui again",
            ),
        }
    }
}

/// The answer to a request that gets none: `code` and what to tell people.
pub fn refusal(code: ErrorCode, message: &str) -> Response {
    failure(ApiError::new(code, message))
}

fn failure(error: ApiError) -> Response {
    let (status, retry_after) = match error.code {
        ErrorCode::BadRequest => (StatusCode::BAD_REQUEST, None),
        ErrorCode::Forbidden => (StatusCode::FORBIDDEN, None),
        ErrorCode::NotFound => (StatusCode::NOT_FOUND, None),
        ErrorCode::MethodNotAllowed => (StatusCode::METHOD_NOT_ALLOWED, None),
        ErrorCode::NotIndexed | ErrorCode::Stale => (StatusCode::CONFLICT, None),
        ErrorCode::TooLarge => (StatusCode::UNPROCESSABLE_ENTITY, None),
        ErrorCode::Busy | ErrorCode::Changing => (StatusCode::SERVICE_UNAVAILABLE, Some("1")),
        ErrorCode::IndexWaiting => (StatusCode::SERVICE_UNAVAILABLE, Some("5")),
        ErrorCode::IndexDamaged => (StatusCode::SERVICE_UNAVAILABLE, None),
        ErrorCode::Internal => (StatusCode::INTERNAL_SERVER_ERROR, None),
    };
    let mut response = with_body(status, json(&ErrorAnswer { error }));
    if let Some(seconds) = retry_after {
        let seconds = header::HeaderValue::from_static(seconds);
        response.headers_mut().insert(header::RETRY_AFTER, seconds);
    }
    response
}

fn with_body(status: StatusCode, body: Vec<u8>) -> Response {
    (status, [(header::CONTENT_TYPE, "application/json")], body).into_response()
}

fn json(value: &impl Serialize) -> Vec<u8> {
    serde_json::to_vec(value).expect("an answer serializes")
}
