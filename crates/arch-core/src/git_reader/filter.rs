//! Glob filters over repository-relative paths.

use gix::bstr::ByteSlice;
use gix::glob::{Pattern, pattern::Case, wildmatch};

use super::Error;

/// Which repository-relative paths to keep.
///
/// Patterns are gitignore-style globs: `**` crosses directories, and a pattern without a `/`
/// matches the file name in any directory (`*.java`). A path is kept when it matches any
/// include pattern (or the include list is empty) and no exclude pattern. A leading `!` or a
/// trailing `/` is rejected: use the exclude list instead. Unlike `.gitignore`, a pattern that
/// names a directory does not cover the files under it: write `generated/**` or
/// `**/generated/**`, not `generated`.
#[derive(Debug, Clone, Default)]
pub struct PathFilter {
    include: Vec<Pattern>,
    exclude: Vec<Pattern>,
}

impl PathFilter {
    /// A filter that keeps every path.
    pub fn all() -> Self {
        Self::default()
    }

    /// Builds a filter from include and exclude globs.
    pub fn new(include: &[&str], exclude: &[&str]) -> Result<Self, Error> {
        Ok(Self {
            include: include.iter().map(|p| parse(p)).collect::<Result<_, _>>()?,
            exclude: exclude.iter().map(|p| parse(p)).collect::<Result<_, _>>()?,
        })
    }

    /// Whether `path` (repository-relative, `/`-separated) passes the filter.
    pub fn matches(&self, path: &str) -> bool {
        let path = path.as_bytes().as_bstr();
        let basename_start = path.rfind_byte(b'/').map(|i| i + 1);
        let hit = |p: &Pattern| {
            p.matches_repo_relative_path(
                path,
                basename_start,
                Some(false),
                Case::Sensitive,
                wildmatch::Mode::NO_MATCH_SLASH_LITERAL,
            )
        };
        (self.include.is_empty() || self.include.iter().any(hit)) && !self.exclude.iter().any(hit)
    }
}

fn parse(text: &str) -> Result<Pattern, Error> {
    let invalid = || Error::InvalidPattern {
        pattern: text.to_owned(),
    };
    if text.starts_with('!') || text.ends_with('/') {
        return Err(invalid());
    }
    Pattern::from_bytes(text.as_bytes()).ok_or_else(invalid)
}
