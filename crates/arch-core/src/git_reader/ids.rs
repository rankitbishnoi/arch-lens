//! Object ids that keep gix out of the public API.

use std::fmt;
use std::str::FromStr;

use super::Error;

macro_rules! object_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name {
            oid: gix::ObjectId,
        }

        impl $name {
            pub(crate) fn from_gix(id: gix::ObjectId) -> Self {
                Self { oid: id }
            }

            pub(crate) fn to_gix(self) -> gix::ObjectId {
                self.oid
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.oid.to_hex())
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({})", stringify!($name), self.oid.to_hex())
            }
        }

        impl FromStr for $name {
            type Err = Error;

            /// Parses a full 40-character hexadecimal SHA-1 id.
            fn from_str(hex: &str) -> Result<Self, Error> {
                if hex.len() != 40 {
                    return Err(Error::InvalidId(hex.to_owned()));
                }
                gix::ObjectId::from_hex(hex.as_bytes())
                    .map(Self::from_gix)
                    .map_err(|_| Error::InvalidId(hex.to_owned()))
            }
        }
    };
}

object_id!(
    /// The id of a blob: git's SHA-1 of a file's bytes. For a `WORKTREE` file it is computed from
    /// the bytes on disk, so an unchanged file has the same id as at the ref.
    BlobId
);

object_id!(
    /// The id of a commit.
    CommitId
);

impl BlobId {
    /// The id whose raw bytes are `bytes`; `None` when they are not as many as an id has.
    pub(crate) fn from_bytes(bytes: &[u8]) -> Option<Self> {
        gix::ObjectId::try_from(bytes).ok().map(Self::from_gix)
    }
}
