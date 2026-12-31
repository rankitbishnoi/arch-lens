//! What a server answers, apart from how it is asked: the answers' types that `arch-core` does not
//! have, the reasons for giving none, and the threads that work them out. Nothing here knows of
//! HTTP.

mod refs;
mod schema;
mod status;
mod worker;

use schemars::JsonSchema;
use serde::Serialize;

pub use refs::{GitRef, HeadRef, MAX_REFS, RefList, refs};
pub use schema::api_schema;
pub use status::{
    IndexState, ListState, RefsState, RefsStatus, SourceStatus, Status, Unreadable, Watching,
    WorktreeStatus,
};
pub use worker::{NoAnswer, Worker};

/// Why a request got no answer. Programs go by this; the text beside it is for people.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// A parameter is missing, unknown or not usable, such as a revision expression.
    BadRequest,
    /// The request does not come from the app's own page.
    Forbidden,
    /// There is no such route, ref, flow, ticket, group or definition.
    NotFound,
    /// The route is asked with another method.
    MethodNotAllowed,
    /// The ref is not indexed, or not yet.
    NotIndexed,
    /// The screen changed since it was answered. Ask for the screen again.
    Stale,
    /// The answer would take more memory than one answer may.
    TooLarge,
    /// Too many requests are waiting. Try again soon.
    Busy,
    /// The ref was indexed again and again during the query. Try again soon.
    Changing,
    /// The index is damaged and is replaced as soon as nothing uses it. Try again later.
    IndexWaiting,
    /// The index is damaged, and was already replaced within the hour.
    IndexDamaged,
    /// Something failed. The terminal that `arch-lens ui` runs in says what.
    Internal,
}

/// Why a request got no answer, and a sentence about it. The sentence names no path outside the
/// repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ApiError {
    /// The reason.
    pub code: ErrorCode,
    /// The sentence.
    pub message: String,
}

impl ApiError {
    /// The error for `code`, with `message`.
    pub fn new(code: ErrorCode, message: &str) -> Self {
        ApiError {
            code,
            message: message.to_owned(),
        }
    }
}

/// The body of every answer that is an error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ErrorAnswer {
    /// What went wrong.
    pub error: ApiError,
}
