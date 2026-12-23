//! Packs, chosen by file extension.

use std::collections::HashMap;
use std::fmt;

use super::checks::settle;
use super::{FileExtraction, LanguagePack, PackError, RegistryError};

/// Which pack, at which version, produced a result. Store it with the result: a result whose
/// stamp no longer matches the registered pack is out of date.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PackStamp {
    /// The pack's [name](LanguagePack::name).
    pub name: &'static str,
    /// The pack's [version](LanguagePack::version).
    pub version: u32,
}

impl PackStamp {
    /// The current stamp of `pack`.
    pub fn of(pack: &dyn LanguagePack) -> Self {
        Self {
            name: pack.name(),
            version: pack.version(),
        }
    }
}

impl fmt::Display for PackStamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.name, self.version)
    }
}

/// The registered packs, each claiming one or more file extensions.
///
/// A path's extension is the text after the last `.` of its file name, matched
/// case-sensitively: `Foo.java` is `java`, `Foo.JAVA` is `JAVA`, and `a.tar.gz` is `gz`. A file
/// name with no dot, or whose only dot is the first or the last character (`.gitignore`,
/// `notes.`), has no extension and no pack.
#[derive(Default)]
pub struct PackRegistry {
    packs: Vec<Box<dyn LanguagePack>>,
    by_extension: HashMap<&'static str, usize>,
}

impl fmt::Debug for PackRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.packs.iter().map(|p| PackStamp::of(p.as_ref())))
            .finish()
    }
}

impl PackRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `pack` for its extensions. Fails, registering nothing, when the name is not
    /// made of `a-z`, `0-9`, `_` and `-`, another pack has the name, an extension is empty or contains `.` or
    /// `/`, or an extension is already claimed.
    pub fn register(&mut self, pack: Box<dyn LanguagePack>) -> Result<(), RegistryError> {
        let name = pack.name();
        let name_ok = !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
        if !name_ok {
            return Err(RegistryError::InvalidName {
                name: name.to_owned(),
            });
        }
        if self.packs.iter().any(|p| p.name() == name) {
            return Err(RegistryError::DuplicateName {
                name: name.to_owned(),
            });
        }
        let mut seen: Vec<&str> = Vec::new();
        for &extension in pack.extensions() {
            if extension.is_empty() || extension.contains(['.', '/']) {
                return Err(RegistryError::InvalidExtension {
                    pack: name.to_owned(),
                    extension: extension.to_owned(),
                });
            }
            let claimed_by = match self.by_extension.get(extension) {
                Some(&i) => Some(self.packs[i].name()),
                None => seen.contains(&extension).then_some(name),
            };
            if let Some(claimed_by) = claimed_by {
                return Err(RegistryError::DuplicateExtension {
                    extension: extension.to_owned(),
                    claimed_by: claimed_by.to_owned(),
                    pack: name.to_owned(),
                });
            }
            seen.push(extension);
        }
        let index = self.packs.len();
        for &extension in pack.extensions() {
            self.by_extension.insert(extension, index);
        }
        self.packs.push(pack);
        Ok(())
    }

    /// The pack that claims `path` (repository-relative, `/`-separated), if any.
    pub fn pack_for(&self, path: &str) -> Option<&dyn LanguagePack> {
        let index = *self.by_extension.get(extension(path)?)?;
        Some(self.packs[index].as_ref())
    }

    /// The registered packs, in registration order. Read each one's stamp with
    /// [`PackStamp::of`] to compare against stored results without running anything.
    pub fn packs(&self) -> impl Iterator<Item = &dyn LanguagePack> {
        self.packs.iter().map(|p| p.as_ref())
    }

    /// Extracts one file's bytes with the pack that claims `path`, and applies core's checks.
    /// Returns `None` when no pack claims the path.
    pub fn extract(
        &self,
        path: &str,
        bytes: &[u8],
    ) -> Option<(PackStamp, Result<FileExtraction, PackError>)> {
        let pack = self.pack_for(path)?;
        Some((PackStamp::of(pack), extract_with(pack, bytes)))
    }
}

/// The extension of `path`, by the rule packs are chosen by (see [`PackRegistry`]).
pub(crate) fn extension(path: &str) -> Option<&str> {
    let file_name = path.rsplit('/').next().unwrap_or(path);
    let dot = file_name.rfind('.')?;
    if dot == 0 || dot + 1 == file_name.len() {
        return None;
    }
    Some(&file_name[dot + 1..])
}

/// Runs `pack` on `bytes` and applies core's checks.
pub(crate) fn extract_with(
    pack: &dyn LanguagePack,
    bytes: &[u8],
) -> Result<FileExtraction, PackError> {
    pack.extract(bytes).map(settle)
}
