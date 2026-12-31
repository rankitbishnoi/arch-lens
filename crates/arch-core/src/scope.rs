//! Confinement for callers that are not the user: MCP tools and the web API.
//!
//! A server is started for one repository. [`RepoScope`] holds that repository and checks what a
//! caller sends before anything is read or written:
//!
//! - **The repository.** [`RepoScope::open`] refuses a repository git would not trust: one owned
//!   by another user, unless `safe.directory` in the user's or the system's git configuration
//!   allows it. Ownership of the git directory, its common directory and the working tree all
//!   count. Running under `sudo`, the user named by `SUDO_UID` counts as the owner, even when the
//!   process is not running as root (git requires root for that).
//! - **Paths.** [`RepoScope::path`] accepts only a normalised repository-relative path, judged
//!   from its text: no absolute path, `..`, backslash, NUL or `.git` segment (including the forms
//!   HFS+ and NTFS treat as `.git`). Symbolic links are not looked at here: the reader and the
//!   writers open working-tree files one directory at a time without following links, so a link
//!   cannot lead outside the working tree. A hard link to a file elsewhere is not detected.
//! - **Revisions.** [`RepoScope::revision`] and the reader itself accept only `HEAD`, branch,
//!   tag and remote-branch names, and commit ids (see [`ReaderHandle::resolve`]).
//! - **Requests.** [`LocalOrigin`] checks the `Host`, `Origin` and `Sec-Fetch-Site` headers of
//!   a request to the local web server, so a page on another site cannot read from it or change
//!   anything through it, by DNS rebinding or otherwise.
//!
//! What it does not do: tell local users apart. Any user on the same machine who can reach the
//! server's port can use it, and that is out of scope until the server has a real access check
//! (see `SECURITY.md`).
//!
//! [`ReaderHandle::resolve`]: crate::git_reader::ReaderHandle::resolve

use std::fmt;
use std::path::{Path, PathBuf};

use crate::git_reader::{self, GitReader, ReadLimits, Source};

/// Everything a scope can refuse with. Messages name local paths (the repository, a file in
/// it), so a route answers a remote caller with its own short text, not this one.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The repository is owned by another user and `safe.directory` does not allow it.
    Untrusted {
        /// The repository's working tree, or its git directory when it has none.
        path: PathBuf,
    },
    /// The repository has no working tree the scope can use: it is bare, or its working tree
    /// does not lead back to it.
    NoWorktree,
    /// A path from a caller is not a normalised repository-relative path outside `.git`.
    InvalidPath {
        /// The path as given.
        path: String,
    },
    /// The request's `Host` header is missing or does not name this server.
    BadHost,
    /// The request's `Origin` header names another site, or a request that changes something
    /// came without one.
    BadOrigin,
    /// The browser says the request came from another site (`Sec-Fetch-Site`).
    CrossSite,
    /// The reader failed or refused, for example a revision expression
    /// ([`git_reader::Error::RevisionNotAllowed`]).
    Reader(git_reader::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Untrusted { path } => write!(
                f,
                "the repository at {} is owned by another user; add it to safe.directory in your git configuration if you trust it",
                path.display()
            ),
            Error::NoWorktree => write!(
                f,
                "this repository has no working tree that can be used (it is bare, or its working tree does not lead back to it)"
            ),
            Error::InvalidPath { path } => {
                // The path comes from a caller and can be long; quote at most 100 characters.
                let mut shown: String = path.chars().take(100).collect();
                if shown.len() < path.len() {
                    shown.push('…');
                }
                write!(
                    f,
                    "{shown:?} is not a normalised repository-relative path outside .git"
                )
            }
            Error::BadHost => f.write_str("the request's Host header does not name this server"),
            Error::BadOrigin => {
                f.write_str("the request does not come from this server's own page")
            }
            Error::CrossSite => f.write_str("the request comes from another site"),
            Error::Reader(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Reader(e) => Some(e),
            _ => None,
        }
    }
}

impl From<git_reader::Error> for Error {
    fn from(e: git_reader::Error) -> Self {
        Error::Reader(e)
    }
}

/// The one repository a server was started for.
#[derive(Debug, Clone)]
pub struct RepoScope {
    reader: GitReader,
}

impl RepoScope {
    /// Finds the repository at or above `path`, as [`GitReader::discover`] does, and refuses it
    /// when it is owned by another user and `safe.directory` does not allow it.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        Self::open_with(path, ReadLimits::default())
    }

    /// As [`RepoScope::open`], with other size limits.
    pub fn open_with(path: impl AsRef<Path>, limits: ReadLimits) -> Result<Self, Error> {
        Self::confine(GitReader::discover_with(path, limits)?)
    }

    /// The scope for `reader`, or [`Error::Untrusted`] when gix trusts it less than fully.
    fn confine(reader: GitReader) -> Result<Self, Error> {
        if reader.trust() != gix::sec::Trust::Full {
            return Err(Error::Untrusted {
                path: reader.handle().path().to_path_buf(),
            });
        }
        Ok(RepoScope { reader })
    }

    /// The repository's reader. Take a [`handle`](GitReader::handle) from it for each thread.
    pub fn reader(&self) -> &GitReader {
        &self.reader
    }

    /// The canonical working tree, which [`RepoPath`]s are relative to.
    pub fn worktree(&self) -> Result<&Path, Error> {
        self.reader.worktree().ok_or(Error::NoWorktree)
    }

    /// `path` as a repository-relative path, or [`Error::InvalidPath`] when it is empty, over
    /// 4,096 bytes, absolute, not normalised (`.`, `..`, an empty segment, a trailing `/`), holds a
    /// backslash or NUL, or has a `.git` segment in any form HFS+ or NTFS would treat as `.git`.
    pub fn path(&self, path: &str) -> Result<RepoPath, Error> {
        if git_reader::is_normal_relative_path(path) {
            Ok(RepoPath(path.to_owned()))
        } else {
            Err(Error::InvalidPath {
                path: path.to_owned(),
            })
        }
    }

    /// `revision` as a [`Source`], or [`git_reader::Error::RevisionNotAllowed`] when its text
    /// is not `HEAD`, a ref name or hex digits, or is a full name outside `refs/heads/`,
    /// `refs/tags/` and `refs/remotes/`. This checks the text only: a branch that is a symbolic
    /// ref to somewhere else passes here and is refused when it is read. `WORKTREE` is not
    /// recognised; pass [`Source::Worktree`].
    pub fn revision(&self, revision: &str) -> Result<Source, Error> {
        git_reader::check_revision(revision)?;
        Ok(Source::Ref(revision.to_owned()))
    }

    /// As [`RepoScope::open_with`], with gix's trust forced to `trust`.
    #[cfg(test)]
    fn open_with_trust(path: &Path, trust: gix::sec::Trust) -> Result<Self, Error> {
        Self::confine(GitReader::discover_with_trust(
            path,
            ReadLimits::default(),
            trust,
        )?)
    }
}

/// A path relative to the repository's working tree, checked by [`RepoScope::path`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RepoPath(String);

impl RepoPath {
    /// The path, with `/` separators.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Its segments, in order; none is empty, `.`, `..` or `.git`.
    pub fn parts(&self) -> impl Iterator<Item = &str> {
        self.0.split('/')
    }
}

impl fmt::Display for RepoPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The headers [`LocalOrigin::check`] reads, as the bytes the request carried. Build it with
/// [`RequestHeaders::new`] and the `with_*` methods, so a header added later does not break
/// callers.
#[derive(Debug, Clone, Copy, Default)]
#[non_exhaustive]
pub struct RequestHeaders<'a> {
    /// The request method, such as `GET`.
    pub method: &'a [u8],
    /// `Host`.
    pub host: Option<&'a [u8]>,
    /// `Origin`.
    pub origin: Option<&'a [u8]>,
    /// `Sec-Fetch-Site`.
    pub sec_fetch_site: Option<&'a [u8]>,
}

impl<'a> RequestHeaders<'a> {
    /// A request with this method and no headers.
    pub fn new(method: &'a [u8]) -> Self {
        RequestHeaders {
            method,
            ..Default::default()
        }
    }

    /// With this `Host` header.
    pub fn with_host(mut self, host: Option<&'a [u8]>) -> Self {
        self.host = host;
        self
    }

    /// With this `Origin` header.
    pub fn with_origin(mut self, origin: Option<&'a [u8]>) -> Self {
        self.origin = origin;
        self
    }

    /// With this `Sec-Fetch-Site` header.
    pub fn with_sec_fetch_site(mut self, site: Option<&'a [u8]>) -> Self {
        self.sec_fetch_site = site;
        self
    }
}

/// The check the local web server runs on every request before any API route, against DNS
/// rebinding and requests from other sites. The server listens on 127.0.0.1 only.
///
/// | Header | Accepted |
/// |---|---|
/// | `Host` | `127.0.0.1:<port>` or `localhost:<port>`, any letter case; required. On port 80, which browsers leave out, also without it |
/// | `Origin` | absent, or `http://127.0.0.1:<port>` or `http://localhost:<port>`, any letter case; required unless the method is `GET` or `HEAD` |
/// | `Sec-Fetch-Site` | absent, `same-origin` or `none`; `same-site` (such as another port on localhost) and `cross-site` are refused |
///
/// A `GET` or `HEAD` with neither `Origin` nor `Sec-Fetch-Site` is accepted, because command-line
/// clients send neither. Browsers without Fetch Metadata send the same for a cross-site
/// `<script>` or `<img>`, so routes the check guards must hold to this: `GET` and `HEAD` change
/// nothing, responses carry `X-Content-Type-Options: nosniff` and a JSON (not script) content
/// type, and no CORS headers are sent. DNS rebinding is still stopped by the `Host` check.
///
/// It is meant for API routes. A link from another site into the UI arrives as `cross-site` and
/// is refused, so the UI's own pages are served outside it.
///
/// It does not keep out other users of the same machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalOrigin {
    port: u16,
}

impl LocalOrigin {
    /// The check for a server listening on 127.0.0.1 at `port`.
    pub fn new(port: u16) -> Self {
        LocalOrigin { port }
    }

    /// `Ok` when the request may go on to a route; otherwise why not.
    pub fn check(&self, request: &RequestHeaders<'_>) -> Result<(), Error> {
        let host = request.host.ok_or(Error::BadHost)?;
        if !self.is_own_host(host) {
            return Err(Error::BadHost);
        }
        if let Some(site) = request.sec_fetch_site
            && !(site.eq_ignore_ascii_case(b"same-origin") || site.eq_ignore_ascii_case(b"none"))
        {
            return Err(Error::CrossSite);
        }
        match request.origin {
            Some(origin) => {
                let own = origin
                    .get(..7)
                    .is_some_and(|scheme| scheme.eq_ignore_ascii_case(b"http://"))
                    && self.is_own_host(&origin[7..]);
                if !own {
                    return Err(Error::BadOrigin);
                }
            }
            None if !matches!(request.method, b"GET" | b"HEAD") => return Err(Error::BadOrigin),
            None => {}
        }
        Ok(())
    }

    /// Whether `value` is `127.0.0.1:<port>` or `localhost:<port>`; the port may be left out when it
    /// is 80.
    fn is_own_host(&self, value: &[u8]) -> bool {
        let port = self.port.to_string();
        ["127.0.0.1", "localhost"].iter().any(|name| {
            if self.port == 80 && value.eq_ignore_ascii_case(name.as_bytes()) {
                return true;
            }
            value.len() == name.len() + 1 + port.len()
                && value[..name.len()].eq_ignore_ascii_case(name.as_bytes())
                && value[name.len()] == b':'
                && &value[name.len() + 1..] == port.as_bytes()
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::disallowed_methods,
        reason = "the fixture is built with the git command line; the scope under test is not"
    )]

    use std::process::Command;

    use super::*;

    /// A fresh repository with one commit, built with a hermetic `git`.
    fn repository(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join(format!("arch-core-scope-{}", std::process::id()))
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("HOME", &dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_AUTHOR_NAME", "Fixture")
                .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
                .env("GIT_COMMITTER_NAME", "Fixture")
                .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        git(&["init", "-q", "--object-format=sha1", "-b", "main"]);
        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "first"]);
        dir
    }

    #[test]
    fn own_repository_opens() {
        let dir = repository("own");
        let scope = RepoScope::open_with_trust(&dir, gix::sec::Trust::Full).unwrap();
        assert_eq!(scope.worktree().unwrap(), dir.canonicalize().unwrap());
        assert!(RepoScope::open(&dir).is_ok());
    }

    /// No test can own a repository as another user without root, so gix's trust is forced to
    /// what it decides for one; the refusal is the same function `open` goes through.
    #[test]
    fn repository_with_reduced_trust_is_refused() {
        let dir = repository("foreign");
        let err = RepoScope::open_with_trust(&dir, gix::sec::Trust::Reduced).unwrap_err();
        assert!(
            matches!(err, Error::Untrusted { ref path } if *path == dir.canonicalize().unwrap()),
            "{err:?}"
        );
        assert!(err.to_string().contains("safe.directory"), "{err}");
    }

    #[test]
    fn a_bare_repository_has_no_worktree_for_paths() {
        let dir = repository("bare_source");
        let bare = dir.with_file_name("bare.git");
        let _ = std::fs::remove_dir_all(&bare);
        let out = Command::new("git")
            .args(["clone", "-q", "--bare"])
            .arg(&dir)
            .arg(&bare)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let scope = RepoScope::open(&bare).unwrap();
        assert!(matches!(scope.worktree(), Err(Error::NoWorktree)));
    }

    #[test]
    fn paths_outside_the_root_are_refused() {
        let dir = repository("paths");
        let scope = RepoScope::open(&dir).unwrap();
        let root_file = dir.canonicalize().unwrap().join("a.txt");
        for path in [
            "",
            "../x",
            "a/../../x",
            "a/..",
            "./a.txt",
            "/etc/passwd",
            root_file.to_str().unwrap(),
            "a\\..\\..\\x",
            "a//b",
            "a/",
            "a\0b",
            ".git/config",
            "src/.git/x",
            ".GIT/config",
            ".git\u{200c}/config",
            "git~1/config",
            ".git::$INDEX_ALLOCATION/config",
            ".git /config",
            &("a/".repeat(2048) + "b"),
        ] {
            let err = scope.path(path).unwrap_err();
            assert!(
                matches!(err, Error::InvalidPath { path: ref p } if p == path),
                "{path:?}: {err:?}"
            );
        }
    }

    #[test]
    fn normal_paths_are_accepted() {
        let dir = repository("normal_paths");
        let scope = RepoScope::open(&dir).unwrap();
        for path in [
            "a.txt",
            "src/main/A.java",
            ".arch/tickets/T-1.json",
            "a:b",
            ".gitignore",
            "..a/b..",
        ] {
            let checked = scope.path(path).unwrap();
            assert_eq!(checked.as_str(), path);
            assert_eq!(checked.parts().collect::<Vec<_>>().join("/"), path);
        }
    }

    #[test]
    fn revision_text_is_checked_before_reading() {
        let dir = repository("revisions");
        let scope = RepoScope::open(&dir).unwrap();
        for spec in [
            ":/x",
            "@{1}",
            ":path",
            "main~1",
            "main^{/x}",
            "main:a.txt",
            "@",
        ] {
            let err = scope.revision(spec).unwrap_err();
            assert!(
                matches!(
                    err,
                    Error::Reader(git_reader::Error::RevisionNotAllowed { ref revision })
                        if revision == spec
                ),
                "{spec}: {err:?}"
            );
        }
        assert_eq!(
            scope.revision("main").unwrap(),
            Source::Ref("main".to_owned())
        );
    }

    fn request<'a>(
        method: &'a str,
        host: Option<&'a str>,
        origin: Option<&'a str>,
        site: Option<&'a str>,
    ) -> RequestHeaders<'a> {
        RequestHeaders {
            method: method.as_bytes(),
            host: host.map(str::as_bytes),
            origin: origin.map(str::as_bytes),
            sec_fetch_site: site.map(str::as_bytes),
        }
    }

    #[test]
    fn host_and_origin_table() {
        let check = LocalOrigin::new(4321);
        let own = Some("127.0.0.1:4321");
        let page = Some("http://127.0.0.1:4321");
        for (method, host, origin, site) in [
            ("GET", own, None, None),
            ("HEAD", Some("localhost:4321"), None, None),
            ("GET", Some("LocalHost:4321"), None, Some("none")),
            ("GET", own, page, Some("same-origin")),
            ("POST", own, page, Some("same-origin")),
            (
                "POST",
                Some("localhost:4321"),
                Some("HTTP://LOCALHOST:4321"),
                None,
            ),
            ("POST", own, Some("http://localhost:4321"), None),
        ] {
            let r = request(method, host, origin, site);
            assert!(check.check(&r).is_ok(), "{r:?}");
        }
        for (method, host, origin, site, refused) in [
            ("GET", None, None, None, "host"),
            ("GET", Some("evil.example:4321"), None, None, "host"),
            ("GET", Some("evil.example"), None, None, "host"),
            ("GET", Some("127.0.0.1"), None, None, "host"),
            ("GET", Some("127.0.0.1:80"), None, None, "host"),
            ("GET", Some("localhost.:4321"), None, None, "host"),
            ("GET", Some("[::1]:4321"), None, None, "host"),
            ("GET", Some("user@127.0.0.1:4321"), None, None, "host"),
            ("GET", Some("127.0.0.1:43210"), None, None, "host"),
            ("GET", own, Some("null"), None, "origin"),
            ("GET", own, Some("http://evil.example"), None, "origin"),
            ("GET", own, Some("https://127.0.0.1:4321"), None, "origin"),
            ("GET", own, Some("http://127.0.0.1:1234"), None, "origin"),
            ("GET", own, Some("http://127.0.0.1:4321/"), None, "origin"),
            ("GET", own, Some("http://"), None, "origin"),
            ("POST", own, None, None, "origin"),
            ("DELETE", own, None, None, "origin"),
            ("GET", own, None, Some("cross-site"), "site"),
            ("GET", own, None, Some("same-site"), "site"),
            ("POST", own, page, Some("cross-site"), "site"),
        ] {
            let r = request(method, host, origin, site);
            let err = check.check(&r).unwrap_err();
            let expected = match refused {
                "host" => matches!(err, Error::BadHost),
                "origin" => matches!(err, Error::BadOrigin),
                _ => matches!(err, Error::CrossSite),
            };
            assert!(expected, "{r:?}: {err:?}");
        }
        // Browsers leave out port 80, and only that one.
        let r = request("POST", Some("localhost"), Some("http://localhost"), None);
        assert!(LocalOrigin::new(80).check(&r).is_ok());
        assert!(LocalOrigin::new(8080).check(&r).is_err());
        let r = request("GET", Some("evil.example"), None, None);
        assert!(LocalOrigin::new(80).check(&r).is_err());
        // Header values need not be UTF-8.
        let r = RequestHeaders {
            method: b"GET",
            host: Some(b"127.0.0.1:4321\xff"),
            ..Default::default()
        };
        assert!(matches!(check.check(&r), Err(Error::BadHost)));
    }
}
