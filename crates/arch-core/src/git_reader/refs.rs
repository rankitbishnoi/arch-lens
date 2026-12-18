//! Refs, `HEAD`, and resolving revisions to commits.

use gix::bstr::ByteSlice;

use super::{CommitId, Error, Head, ReaderHandle, RefInfo, Refs, Source};

impl ReaderHandle {
    /// Lists local branches, remote-tracking branches and tags, and what `HEAD` is. A ref that
    /// does not lead to a commit (a tag on a tree, a dangling symbolic ref) is counted in
    /// [`Refs::skipped`] rather than failing the listing.
    pub fn refs(&self) -> Result<Refs, Error> {
        let platform = self.repo.references().map_err(Error::object)?;
        let mut skipped = 0;
        let local = self.collect(
            platform.local_branches().map_err(Error::object)?,
            &mut skipped,
        );
        let remote = self.collect(
            platform.remote_branches().map_err(Error::object)?,
            &mut skipped,
        );
        let tags = self.collect(platform.tags().map_err(Error::object)?, &mut skipped);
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
        skipped: &mut usize,
    ) -> Vec<RefInfo> {
        let mut out = Vec::new();
        for reference in iter {
            match reference.ok().and_then(|r| ref_info(r)) {
                Some(info) => out.push(info),
                None => *skipped += 1,
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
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
        let mut head = head;
        let target = head.peel_to_commit().map_err(|_| Error::NotACommit {
            name: name.clone().unwrap_or_else(|| "HEAD".to_owned()),
        })?;
        let target = CommitId::from_gix(target.id);
        Ok(match (detached, name) {
            (false, Some(name)) => Head::Branch { name, target },
            _ => Head::Detached(target),
        })
    }

    /// Resolves a revision (branch, tag, remote branch, `HEAD`, hex id) to the commit it leads to.
    pub fn resolve(&self, spec: &str) -> Result<CommitId, Error> {
        match self.repo.rev_parse_single(spec) {
            Ok(id) => {
                let object = id.object().map_err(Error::object)?;
                let commit = object
                    .peel_to_kind(gix::object::Kind::Commit)
                    .map_err(|_| Error::NotACommit {
                        name: spec.to_owned(),
                    })?;
                Ok(CommitId::from_gix(commit.id))
            }
            Err(_) => Err(self.not_found(spec)),
        }
    }

    /// The full name of the ref `spec` names, such as `refs/heads/main` for `main`, looked up
    /// the way git looks up a short name. `HEAD` on a branch gives the branch. `None` when
    /// `spec` names no ref: a hex id, an expression such as `HEAD~1`, or a detached `HEAD`.
    pub(crate) fn full_ref_name(&self, spec: &str) -> Option<String> {
        if matches!(spec, "HEAD" | "@") {
            return match self.head() {
                Ok(Head::Branch { name, .. }) if name.starts_with("refs/") => Some(name),
                _ => None,
            };
        }
        let reference = self.repo.try_find_reference(spec).ok()??;
        let name = reference.name().as_bstr().to_str().ok()?.to_owned();
        name.starts_with("refs/").then_some(name)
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
        if matches!(spec, "HEAD" | "@")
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

fn ref_info(mut reference: gix::Reference<'_>) -> Option<RefInfo> {
    let name = reference.name().as_bstr().to_str().ok()?.to_owned();
    let short_name = reference.name().shorten().to_str().ok()?.to_owned();
    let commit = reference.peel_to_kind(gix::object::Kind::Commit).ok()?;
    Some(RefInfo {
        name,
        short_name,
        target: CommitId::from_gix(commit.id),
    })
}
