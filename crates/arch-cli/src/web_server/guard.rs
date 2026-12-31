//! Refuses requests to the API that other websites sent.

use arch_core::scope::{LocalOrigin, RequestHeaders};
use axum::extract::{Request, State};
use axum::http::{HeaderName, HeaderValue, header};
use axum::middleware::Next;
use axum::response::Response;

use super::routes::refusal;
use crate::service::ErrorCode;

/// Lets a request for anything under `/api` through only when it comes from the app's own page or
/// from no page at all, such as `curl` (see [`LocalOrigin`]). Nothing of the API is kept by the
/// browser. Other paths are not for this to judge: a link to the app comes from another site.
pub async fn guard(State(origin): State<LocalOrigin>, request: Request, next: Next) -> Response {
    let path = request.uri().path();
    if path != "/api" && !path.starts_with("/api/") {
        return next.run(request).await;
    }
    let mut response = if is_own(origin, &request) {
        next.run(request).await
    } else {
        refusal(
            ErrorCode::Forbidden,
            "only the page that arch-lens serves may ask",
        )
    };
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn is_own(origin: LocalOrigin, request: &Request) -> bool {
    let header = |name: HeaderName| request.headers().get(name).map(HeaderValue::as_bytes);
    let headers = RequestHeaders::new(request.method().as_str().as_bytes())
        .with_host(header(header::HOST))
        .with_origin(header(header::ORIGIN))
        .with_sec_fetch_site(header(HeaderName::from_static("sec-fetch-site")));
    origin.check(&headers).is_ok()
}
