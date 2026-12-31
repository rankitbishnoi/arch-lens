//! Refs, `HEAD`, and resolving revisions to commits.

use std::collections::HashMap;

use gix::bstr::ByteSlice;
use gix::objs::Kind;

use super::{CommitId, Error, Head, ReaderHandle, RefInfo, Refs, Source};

impl ReaderHandle {
    /// Lists local branches, remote-tracking branches and tags, and what `HEAD` is. A ref that
    /// does not lead to a commit (a tag on a tree, a dangling symbolic ref), or only through an
    /// annotated tag of over 1 MiB, is counted in [`Refs::skipped`] rather than failing the listing.
    /// A `HEAD` like that does fail it.
    ///
    /// Each tag object is read once, however many refs lead to it, and what is no tag is not read at
    /// all. Not bounded is what git's own storage can cost: many small tags stored as deltas on a huge
    /// object, or in a long chain, still take long.
    pub fn refs(&self) -> Result<Refs, Error> {
        self.refs_with(&mut Peeled::new())
    }

    fn refs_with(&self, peeled: &mut Peeled) -> Result<Refs, Error> {
        let platform = self.repo.references().map_err(Error::object)?;
        let mut skipped = 0;
        let local = self.collect(
            platform.local_branches().map_err(Error::object)?,
            peeled,
            &mut skipped,
        );
        let remote = self.collect(
            platform.remote_branches().map_err(Error::object)?,
            peeled,
            &mut skipped,
        );
        let tags = self.collect(
            platform.tags().map_err(Error::object)?,
            peeled,
            &mut skipped,
        );
        Ok(Refs {
            head: self.head()?,
            local,
            remote,
            tags,
            skipped,
        })
    }

    fn collect<'r, E>(
        &self,
        iter: impl Iterator<Item = Result<gix::Reference<'r>, E>>,
        peeled: &mut Peeled,
        skipped: &mut usize,
    ) -> Vec<RefInfo> {
        let mut out = Vec::new();
        for reference in iter {
            match reference.ok().and_then(|r| self.ref_info(r, peeled)) {
                Some(info) => out.push(info),
                None => *skipped += 1,
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    fn ref_info(&self, mut reference: gix::Reference<'_>, peeled: &mut Peeled) -> Option<RefInfo> {
        let name = reference.name().as_bstr().to_str().ok()?.to_owned();
        let short_name = reference.name().shorten().to_str().ok()?.to_owned();
        let object = reference.follow_to_object().ok()?.detach();
        Some(RefInfo {
            name,
            short_name,
            target: CommitId::from_gix(self.peeled(object, peeled)?),
        })
    }

    /// The commit `id` is or leads to through tags. `known` has what earlier calls found.
    fn peeled(&self, id: gix::ObjectId, known: &mut Peeled) -> Option<gix::ObjectId> {
        let mut passed = Vec::new();
        let mut at = id;
        let commit = loop {
            if let Some(found) = known.get(&at) {
                break *found;
            }
            passed.push(at);
            // Tags in a forged repository can lead back to themselves, which then finds this.
            known.insert(at, None);
            let Ok(header) = self.repo.find_header(at) else {
                break None;
            };
            match header.kind() {
                Kind::Commit => break Some(at),
                Kind::Tag if header.size() <= MAX_TAG_BYTES => {}
                _ => break None,
            }
            let tag = self
                .repo
                .find_object(at)
                .ok()
                .and_then(|o| o.try_into_tag().ok());
            match tag.and_then(|t| t.target_id().ok().map(|id| id.detach())) {
                Some(next) => at = next,
                None => break None,
            }
        };
        known.extend(passed.into_iter().map(|id| (id, commit)));
        commit
    }

    /// What `HEAD` is.
    pub fn head(&self) -> Result<Head, Error> {
        let head = self.repo.head().map_err(Error::object)?;
        let name = head
            .referent_name()
            .map(|n| n.as_bstr().to_str_lossy().into_owned());
        if head.is_unborn() {
            return Ok(Head::Unborn {
                name: name.unwrap_or_default(),
            });
        }
        let detached = head.is_detached();
        let object = head.id().map(|id| id.detach());
        let target = object.and_then(|id| self.peeled(id, &mut Peeled::new()));
        let target = CommitId::from_gix(target.ok_or_else(|| Error::NotACommit {
            name: name.clone().unwrap_or_else(|| "HEAD".to_owned()),
        })?);
        Ok(match (detached, name) {
            (false, Some(name)) => Head::Branch { name, target },
            _ => Head::Detached(target),
        })
    }

    /// Resolves a revision to the commit it leads to. Only `HEAD`, a branch, tag or remote-branch
    /// name (short, such as `main`, `v1.0`, `origin/main` or `origin`, or full, such as
    /// `refs/heads/main`) and a commit id (4 to 40 hex digits) are accepted. An expression
    /// (`HEAD~1`, `main^`, `:/text`, `@{1}`, `main:path`, `a..b`), `@`, a name over 1,024 bytes,
    /// a full name outside `refs/heads/`, `refs/tags/` and `refs/remotes/` (such as
    /// `refs/stash`), and a symbolic ref that leads outside them fail with
    /// [`Error::RevisionNotAllowed`].
    ///
    /// Nothing outside those three namespaces is used: a short name is looked up only as
    /// `refs/<name>` when that lands in one of them, then `refs/tags/<name>`,
    /// `refs/heads/<name>`, `refs/remotes/<name>` and `refs/remotes/<name>/HEAD`, in git's
    /// order. So `stash` and `FETCH_HEAD` name nothing ([`Error::RefNotFound`]), and `stash`
    /// can name a branch called `stash` where git would pick the stash. The text is never handed
    /// to git's revision parser. An id is looked up in the object database only, never as a ref
    /// name; a full 40-digit id is looked up before any ref, so a ref named like a commit id
    /// cannot stand in for that commit. An id reaches any commit in the repository, including
    /// ones no ref leads to, such as a dropped stash.
    pub fn resolve(&self, spec: &str) -> Result<CommitId, Error> {
        match self.locate(spec)? {
            Some(Located::Ref { commit, .. }) => commit?.ok_or_else(|| self.not_found(spec)),
            Some(Located::Id(commit)) => Ok(commit),
            None => Err(self.not_found(spec)),
        }
    }

    /// The full name of the ref `spec` names, such as `refs/heads/main` for `main`, looked up
    /// as [`ReaderHandle::resolve`] looks it up. `HEAD` on a branch gives the branch. `None`
    /// when `spec` names no ref [`ReaderHandle::resolve`] accepts: a commit id, a detached
    /// `HEAD`, an unborn branch, a ref whose full name is over 1,024 bytes, or a revision it
    /// refuses or cannot find. A ref that cannot be read, or whose commit cannot be read, still
    /// has its name, so its file list is not taken for gone.
    pub(crate) fn full_ref_name(&self, spec: &str) -> Option<String> {
        let name = self.full_ref_name_unchecked(spec)?;
        // A name over the revision limit could not be looked up again by that name.
        (name.len() <= MAX_REVISION_BYTES).then_some(name)
    }

    fn full_ref_name_unchecked(&self, spec: &str) -> Option<String> {
        match self.locate(spec) {
            Ok(Some(Located::Ref { name, commit })) => match commit {
                Ok(Some(_)) => Some(name),
                Err(e) if !matches!(e, Error::RevisionNotAllowed { .. }) => Some(name),
                _ => None,
            },
            _ => None,
        }
    }

    /// What `spec` names, or `None` when it is allowed but names nothing.
    fn locate(&self, spec: &str) -> Result<Option<Located>, Error> {
        let kind = check_revision(spec)?;
        if kind == Revision::Head {
            let Lookup::Found(head) = self.find_exact("HEAD") else {
                return Ok(None);
            };
            let branch = match head.target() {
                gix::refs::TargetRef::Symbolic(name) => Some(name.as_bstr().to_string()),
                gix::refs::TargetRef::Object(_) => None,
            };
            let commit = self.peel_allowed(spec, head);
            return match branch {
                Some(name) => Ok(Some(Located::Ref { name, commit })),
                None => Ok(commit?.map(Located::Id)),
            };
        }
        if kind == Revision::FullId
            && let Some(commit) = self.commit_by_id(spec)?
        {
            return Ok(Some(Located::Id(commit)));
        }
        for name in ref_candidates(spec) {
            match self.find_exact(&name) {
                Lookup::Found(reference) => {
                    let commit = self.peel_allowed(spec, reference);
                    // A symbolic ref to a missing ref is skipped, as git skips it.
                    if !matches!(commit, Ok(None)) {
                        return Ok(Some(Located::Ref { name, commit }));
                    }
                }
                // A full name that cannot be read still names that ref: it fails to resolve
                // but is not taken for gone. A short name goes on to its next candidate.
                Lookup::Unreadable if name == spec => {
                    let commit = Err(self.not_found(spec));
                    return Ok(Some(Located::Ref { name, commit }));
                }
                Lookup::Unreadable | Lookup::Missing => {}
            }
        }
        if kind == Revision::ShortId {
            return Ok(self.commit_by_id(spec)?.map(Located::Id));
        }
        Ok(None)
    }

    /// The ref named exactly `full_name`. After a miss, gix also tries the name under
    /// `.git/tags/`, `.git/heads/` and `.git/remotes/` (such as `.git/heads/refs/heads/x`); what
    /// it finds there has another name and counts as missing. A ref that cannot be read (a
    /// damaged ref file or `packed-refs`) is told apart from a missing one, and its error is
    /// dropped, since it can quote the file.
    fn find_exact(&self, full_name: &str) -> Lookup<'_> {
        match self.repo.try_find_reference(full_name) {
            Ok(Some(r)) if r.name().as_bstr() == full_name => Lookup::Found(r),
            Ok(_) => Lookup::Missing,
            Err(_) => Lookup::Unreadable,
        }
    }

    /// The commit `reference` leads to, following symbolic refs only into allowed namespaces;
    /// `None` when a symbolic ref on the way leads to a ref that does not exist (an unborn
    /// branch).
    fn peel_allowed<'r>(
        &'r self,
        spec: &str,
        mut reference: gix::Reference<'r>,
    ) -> Result<Option<CommitId>, Error> {
        for _ in 0..=MAX_SYMBOLIC_HOPS {
            let next = match reference.target() {
                gix::refs::TargetRef::Object(id) => {
                    return self.peel_to_commit(spec, id.to_owned()).map(Some);
                }
                gix::refs::TargetRef::Symbolic(next) => next.as_bstr().to_string(),
            };
            if !allowed_ref(&next) {
                return Err(not_allowed(spec));
            }
            match self.find_exact(&next) {
                Lookup::Found(r) => reference = r,
                Lookup::Missing => return Ok(None),
                Lookup::Unreadable => return Err(self.not_found(spec)),
            }
        }
        Err(not_allowed(spec))
    }

    /// The commit an object id leads to, peeling tags.
    fn peel_to_commit(&self, spec: &str, id: gix::ObjectId) -> Result<CommitId, Error> {
        let object = self.repo.find_object(id).map_err(Error::object)?;
        let commit = object
            .peel_to_kind(gix::object::Kind::Commit)
            .map_err(|_| Error::NotACommit {
                name: spec.to_owned(),
            })?;
        Ok(CommitId::from_gix(commit.id))
    }

    /// The commit an id or a unique id prefix names, looked up in the object database only.
    /// `None` when no object has it, or when the prefix is ambiguous.
    fn commit_by_id(&self, hex: &str) -> Result<Option<CommitId>, Error> {
        let Ok(prefix) = gix::hash::Prefix::from_hex(hex) else {
            return Ok(None);
        };
        match self
            .repo
            .objects
            .lookup_prefix(prefix, None)
            .map_err(Error::object)?
        {
            Some(Ok(id)) => self.peel_to_commit(hex, id).map(Some),
            Some(Err(())) | None => Ok(None),
        }
    }

    /// The error for a revision that did not resolve, telling an empty repository and an
    /// unborn `HEAD` apart from a missing ref.
    fn not_found(&self, spec: &str) -> Error {
        let any_ref = self
            .repo
            .references()
            .ok()
            .and_then(|p| p.all().ok().map(|mut it| it.next().is_some()))
            .unwrap_or(false);
        if !any_ref && matches!(self.head(), Ok(Head::Unborn { .. })) {
            return Error::EmptyRepository {
                path: self.path.clone(),
            };
        }
        if spec == "HEAD"
            && let Ok(Head::Unborn { name }) = self.head()
        {
            return Error::UnbornHead { branch: name };
        }
        Error::RefNotFound {
            name: spec.to_owned(),
            shallow: self.is_shallow(),
        }
    }

    /// The commit a commit-like source names; `WORKTREE` has none.
    pub(crate) fn commit_of(&self, source: &Source) -> Result<CommitId, Error> {
        match source {
            Source::Ref(spec) => self.resolve(spec),
            Source::Commit(id) => match self.repo.try_find_header(id.to_gix()) {
                Ok(Some(header)) if header.kind() == gix::object::Kind::Commit => Ok(*id),
                Ok(Some(_)) => Err(Error::NotACommit {
                    name: id.to_string(),
                }),
                Ok(None) => Err(Error::RefNotFound {
                    name: id.to_string(),
                    shallow: self.is_shallow(),
                }),
                Err(e) => Err(Error::object(e)),
            },
            Source::Worktree => Err(Error::InvalidSourcePair),
        }
    }
}

/// What the objects that refs lead to come to: a commit, or none.
type Peeled = HashMap<gix::ObjectId, Option<gix::ObjectId>>;

/// The largest annotated tag that is read when refs are listed.
const MAX_TAG_BYTES: u64 = 1 << 20;

/// The longest revision accepted, in bytes.
pub const MAX_REVISION_BYTES: usize = 1024;

/// The most symbolic refs followed from one name.
const MAX_SYMBOLIC_HOPS: usize = 5;

/// The outcome of looking one ref up by its full name.
enum Lookup<'r> {
    Found(gix::Reference<'r>),
    Missing,
    Unreadable,
}

/// What a revision names.
enum Located {
    /// A ref in an allowed namespace, by its full name, and the commit it leads to: `None` for
    /// an unborn branch, an error when a symbolic ref leads outside the namespaces or the commit
    /// cannot be read.
    Ref {
        name: String,
        commit: Result<Option<CommitId>, Error>,
    },
    /// A commit, by id or through a detached `HEAD`.
    Id(CommitId),
}

/// The full names a short name may stand for, in git's order, keeping only those in an allowed
/// namespace. A full name in one stands for itself.
fn ref_candidates(spec: &str) -> Vec<String> {
    if spec.starts_with("refs/") {
        return vec![spec.to_owned()];
    }
    [
        format!("refs/{spec}"),
        format!("refs/tags/{spec}"),
        format!("refs/heads/{spec}"),
        format!("refs/remotes/{spec}"),
        format!("refs/remotes/{spec}/HEAD"),
    ]
    .into_iter()
    .filter(|name| allowed_ref(name))
    .collect()
}

/// The ref namespaces a revision may lead to.
const ALLOWED_REF_PREFIXES: [&str; 3] = ["refs/heads/", "refs/tags/", "refs/remotes/"];

/// What kind of revision a caller's text is, once it passed [`check_revision`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Revision {
    /// `HEAD`.
    Head,
    /// Exactly 40 hex digits: looked up as an object first, then as a ref.
    FullId,
    /// 4 to 39 hex digits: looked up as a ref first, then as an id prefix.
    ShortId,
    /// Any other valid ref name, short or full.
    Name,
}

/// Classifies `spec` by its text alone, refusing anything that is not `HEAD`, a valid ref name
/// or hex digits, and full names (`refs/...`) outside the allowed namespaces. Whether a
/// symbolic ref leads to an allowed one is only known once it is looked up.
pub(crate) fn check_revision(spec: &str) -> Result<Revision, Error> {
    if spec == "HEAD" {
        return Ok(Revision::Head);
    }
    if spec.len() > MAX_REVISION_BYTES
        || gix::validate::reference::name_partial(spec.into()).is_err()
    {
        return Err(not_allowed(spec));
    }
    if spec.starts_with("refs/") && !allowed_ref(spec) {
        return Err(not_allowed(spec));
    }
    let hex = spec.bytes().all(|b| b.is_ascii_hexdigit());
    Ok(match spec.len() {
        40 if hex => Revision::FullId,
        4..=39 if hex => Revision::ShortId,
        _ => Revision::Name,
    })
}

fn allowed_ref(full_name: &str) -> bool {
    ALLOWED_REF_PREFIXES
        .iter()
        .any(|prefix| full_name.starts_with(prefix))
}

fn not_allowed(spec: &str) -> Error {
    Error::RevisionNotAllowed {
        revision: spec.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::disallowed_methods,
        reason = "the fixture is built with the git command line; the reader under test is not"
    )]

    use std::process::Command;

    use super::*;
    use crate::git_reader::GitReader;

    /// Were each tag read again for every ref, a chain of 10,000 with 10,000 refs on it would take
    /// minutes.
    #[test]
    fn a_tag_is_read_once_in_a_listing() {
        let dir = std::env::temp_dir().join(format!("arch-core-refs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q", "--object-format=sha1"]);
        git(&["commit", "-q", "--allow-empty", "-m", "first"]);
        git(&["tag", "-a", "-m", "1", "one", "HEAD"]);
        git(&["tag", "-a", "-m", "2", "two", "one"]);
        let id = |name| gix::ObjectId::from_hex(git(&["rev-parse", name]).as_bytes()).unwrap();
        let (commit, one, two) = (id("HEAD"), id("one"), id("two"));
        let reader = GitReader::open_isolated(&dir).unwrap().handle();

        let mut known = Peeled::new();
        assert_eq!(reader.peeled(two, &mut known), Some(commit));
        assert_eq!(known.len(), 3, "the two tags and the commit");
        assert!(known.values().all(|found| *found == Some(commit)));

        // What is known is not looked up again.
        let mut known = Peeled::from([(one, None)]);
        assert_eq!(reader.peeled(two, &mut known), None);
        // And one listing shares it between its refs.
        let mut known = Peeled::from([(one, None)]);
        let refs = reader.refs_with(&mut known).unwrap();
        assert_eq!((refs.tags.len(), refs.skipped), (0, 2));
        assert!(known.contains_key(&two));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
