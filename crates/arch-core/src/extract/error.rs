//! Errors from packs and from the registry.

use std::fmt;

/// A pack could not extract anything from a file. The file is flagged and the run goes on.
///
/// It holds only text and a line, so it can be stored with the file's other results and a
/// failing file need not be parsed again until the pack's version changes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct PackError {
    /// What went wrong, for a person to read.
    pub message: String,
    /// The 0-based line it concerns, when there is one.
    pub line: Option<u32>,
}

impl PackError {
    /// An error with a message and no line.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            line: None,
        }
    }

    /// The same error, at a 0-based line.
    pub fn at_line(mut self, line: u32) -> Self {
        self.line = Some(line);
        self
    }
}

impl fmt::Display for PackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(f, "line {}: {}", u64::from(line) + 1, self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for PackError {}

/// A pack could not be registered. Nothing is registered when this is returned.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RegistryError {
    /// The pack's name is empty, or has a character other than `a-z`, `0-9`, `_` and `-`.
    InvalidName {
        /// The name as given.
        name: String,
    },
    /// Another registered pack already has this name.
    DuplicateName {
        /// The name.
        name: String,
    },
    /// An extension is empty, or contains `.` or `/`.
    InvalidExtension {
        /// The pack that declared it.
        pack: String,
        /// The extension as given.
        extension: String,
    },
    /// Another pack, or the same pack twice, already claims this extension.
    DuplicateExtension {
        /// The extension.
        extension: String,
        /// The pack that claims it first.
        claimed_by: String,
        /// The pack being registered.
        pack: String,
    },
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RegistryError::InvalidName { name } => write!(
                f,
                "{name:?} is not a valid pack name: use only a-z, 0-9, '_' and '-'"
            ),
            RegistryError::DuplicateName { name } => {
                write!(f, "a pack named {name:?} is already registered")
            }
            RegistryError::InvalidExtension { pack, extension } => write!(
                f,
                "pack {pack:?} declares {extension:?}, which is not a valid extension: give it without the dot, with no '.' or '/'"
            ),
            RegistryError::DuplicateExtension {
                extension,
                claimed_by,
                pack,
            } => write!(
                f,
                "pack {pack:?} claims {extension:?}, which pack {claimed_by:?} already claims; one extension has one pack"
            ),
        }
    }
}

impl std::error::Error for RegistryError {}
