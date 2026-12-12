//! The reader's error type.

use std::fmt;
use std::path::PathBuf;

/// A boxed underlying cause, kept opaque so no dependency's error type is part of the API.
pub type Cause = Box<dyn std::error::Error + Send + Sync + 'static>;

/// Everything the git reader can fail with.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// No git repository at or above the path.
    NotARepository {
        /// The path that was searched from.
        path: PathBuf,
        /// What the lookup reported.
        source: Cause,
    },
    /// The repository uses an object format other than SHA-1 (for example SHA-256).
    UnsupportedHash {
        /// The repository path.
        path: PathBuf,
    },
    /// The repository has no commits and no refs, so there is nothing to read at `HEAD`.
    EmptyRepository {
        /// The repository path.
        path: PathBuf,
    },
    /// `HEAD` points at a branch with no commits yet (for example a new orphan branch), in a
    /// repository that does have other refs.
    UnbornHead {
        /// The branch `HEAD` names.
        branch: String,
    },
    /// The ref or revision does not exist.
    RefNotFound {
        /// The name as given.
        name: String,
        /// The repository is a shallow clone, so the ref may simply not have been fetched.
        shallow: bool,
    },
    /// The ref exists but does not lead to a commit (for example a tag on a tree).
    NotACommit {
        /// The name as given.
        name: String,
    },
    /// The two commits share no history.
    NoMergeBase {
        /// The first side.
        a: String,
        /// The second side.
        b: String,
    },
    /// No merge-base was found and the repository is shallow: the common history may lie past
    /// the shallow boundary.
    ShallowMergeBase {
        /// The first side.
        a: String,
        /// The second side.
        b: String,
    },
    /// `WORKTREE` was asked for, but the repository has no working tree the reader can use: it
    /// is bare, or its working tree does not lead back to it (for example `core.worktree`
    /// pointing elsewhere).
    NoWorktree,
    /// A `WORKTREE` file changed (content or type) between being listed and being read.
    ChangedSinceListed {
        /// The repository-relative path.
        path: String,
    },
    /// A `WORKTREE` path was absolute, not normalised, inside `.git`, or under a symbolic link.
    InvalidPath {
        /// The path as given.
        path: String,
    },
    /// A glob uses a form the filter does not support (a leading `!` or a trailing `/`), or does
    /// not parse.
    InvalidPattern {
        /// The pattern as given.
        pattern: String,
    },
    /// A text id was not a full 40-character hexadecimal SHA-1.
    InvalidId(String),
    /// `WORKTREE` cannot be used here: it has no commit (merge-base), or both sides are
    /// `WORKTREE`.
    InvalidSourcePair,
    /// Reading a file from disk failed.
    Io {
        /// The file.
        path: PathBuf,
        /// The I/O error.
        source: std::io::Error,
    },
    /// The object database or reference store failed: a missing or corrupt object, or a
    /// partial clone without the object.
    Object {
        /// What failed.
        source: Cause,
    },
}

impl Error {
    pub(crate) fn object(source: impl Into<Cause>) -> Self {
        Error::Object {
            source: source.into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotARepository { path, .. } => {
                write!(f, "no git repository at or above {}", path.display())
            }
            Error::UnsupportedHash { path } => write!(
                f,
                "the repository at {} uses an object format other than SHA-1, which is not supported",
                path.display()
            ),
            Error::EmptyRepository { path } => write!(
                f,
                "the repository at {} has no commits yet, so there is nothing to read at HEAD",
                path.display()
            ),
            Error::UnbornHead { branch } => {
                write!(f, "HEAD points at {branch}, which has no commits yet")
            }
            Error::RefNotFound { name, shallow } => {
                write!(f, "no ref or revision named {name:?}")?;
                if *shallow {
                    write!(
                        f,
                        "; this is a shallow clone, so it may not have been fetched (fetch it, or fetch with more depth)"
                    )?;
                }
                Ok(())
            }
            Error::NotACommit { name } => write!(f, "{name:?} does not point at a commit"),
            Error::NoMergeBase { a, b } => {
                write!(
                    f,
                    "{a} and {b} have no common history, so there is no merge-base"
                )
            }
            Error::ShallowMergeBase { a, b } => write!(
                f,
                "no merge-base of {a} and {b} within the fetched history: this is a shallow clone; fetch more history (for example `git fetch --unshallow`)"
            ),
            Error::NoWorktree => write!(
                f,
                "this repository has no working tree the reader can use (it is bare, or its working tree does not lead back to it)"
            ),
            Error::ChangedSinceListed { path } => {
                write!(
                    f,
                    "{path} changed on disk after it was listed; list it again"
                )
            }
            Error::InvalidPath { path } => write!(
                f,
                "{path:?} is not a normalised repository-relative path outside .git and symbolic links"
            ),
            Error::InvalidPattern { pattern } => write!(
                f,
                "unsupported glob {pattern:?}: a leading '!' or a trailing '/' is not allowed; use the exclude list instead"
            ),
            Error::InvalidId(text) => write!(f, "{text:?} is not a full SHA-1 id"),
            Error::InvalidSourcePair => write!(
                f,
                "WORKTREE cannot be used here: it has no commit, and cannot be compared with itself"
            ),
            Error::Io { path, .. } => write!(f, "could not read {}", path.display()),
            Error::Object { .. } => write!(f, "could not read from the git repository"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::NotARepository { source, .. } | Error::Object { source } => {
                Some(source.as_ref())
            }
            Error::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}
