//! What joins imports to types, stored for each file: one row of the `links` table with a key for
//! every type the file declares and for everything it imports. The rows depend on the file alone,
//! so every list that holds it shares them, and joining a whole list reads nothing else.
//!
//! The table is apart from `blobs` because SQLite reads past a row's long columns to reach those
//! after them, and a row here has a checksum of its own, so a list is read without `blobs`.

use rusqlite::{Connection, params};

use crate::extract::{FileExtraction, ImportTarget, LanguagePack};

use super::IndexError;
use super::encode::{Bad, Writer, checksum};
use super::schema::MAX_DEFINITIONS;

/// The most different imports stored for one file. Those past it are counted with the ones the
/// pack could not tell.
pub(crate) const MAX_IMPORT_KEYS: usize = 65_536;

/// The bytes one import takes: the hash of what it names.
pub(crate) const IMPORT_BYTES: usize = 8;

/// The bytes one type takes: its hash, and the position of its top-level type in the file.
pub(crate) const TYPE_BYTES: usize = 12;

/// The position stored for a type that is in no top-level type, such as one in a function.
const NO_TYPE: u32 = u32::MAX;

/// The hash of a type's id and label: the label tells apart two types that share an id. It is not a
/// cryptographic hash: whoever writes both names can make two of them hash alike, and then an import
/// of one also finds the other.
fn node_hash(id: &[u8], label: &[u8]) -> u64 {
    let mut w = Writer::default();
    w.bytes(id);
    w.bytes(label);
    xxhash_rust::xxh3::xxh3_64(&w.0)
}

/// What one file imports: hashes, sorted, each once, so ten imports of one type are one key.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ImportKeys {
    /// The types named, by [`node_hash`].
    nodes: Vec<u64>,
    /// The namespaces imported whole, by the hash of their name.
    namespaces: Vec<u64>,
    /// Imports whose target the pack could not tell, or that did not fit.
    not_told: u32,
}

impl ImportKeys {
    /// What `file` imports, as `pack` tells it.
    pub(crate) fn of(pack: &dyn LanguagePack, file: &FileExtraction) -> Self {
        let mut keys = ImportKeys::default();
        for import in &file.imports {
            match pack.import_target(file, import) {
                Some(ImportTarget::Node { id, label }) => {
                    keys.nodes.push(node_hash(id.as_bytes(), label.as_bytes()));
                }
                Some(ImportTarget::Namespace(name)) => {
                    let hash = xxhash_rust::xxh3::xxh3_64(name.as_bytes());
                    keys.namespaces.push(hash);
                }
                None => keys.not_told = keys.not_told.saturating_add(1),
            }
        }
        for hashes in [&mut keys.nodes, &mut keys.namespaces] {
            hashes.sort_unstable();
            hashes.dedup();
        }
        let nodes = keys.nodes.len().min(MAX_IMPORT_KEYS);
        let namespaces = keys.namespaces.len().min(MAX_IMPORT_KEYS - nodes);
        let over = keys.len() - nodes - namespaces;
        keys.nodes.truncate(nodes);
        keys.namespaces.truncate(namespaces);
        keys.not_told = keys
            .not_told
            .saturating_add(u32::try_from(over).unwrap_or(u32::MAX));
        keys
    }

    /// How many keys there are.
    pub(crate) fn len(&self) -> usize {
        self.nodes.len() + self.namespaces.len()
    }
}

/// What [`type_keys`] needs of one definition.
pub(crate) struct Declared<'a> {
    pub(crate) id: &'a [u8],
    pub(crate) label: &'a [u8],
    pub(crate) is_type: bool,
    /// The position of the definition around it.
    pub(crate) parent: Option<i64>,
}

/// The `types` column of a file with these definitions, in order.
pub(crate) fn type_keys<'a>(definitions: impl Iterator<Item = Declared<'a>>) -> Vec<u8> {
    let mut out = Vec::new();
    // The top-level type around each definition so far. Parents come first.
    let mut tops: Vec<u32> = Vec::new();
    for (at, d) in definitions.enumerate() {
        let top = match d.parent {
            None if d.is_type => u32::try_from(at).unwrap_or(NO_TYPE),
            None => NO_TYPE,
            Some(p) => usize::try_from(p)
                .ok()
                .and_then(|p| tops.get(p).copied())
                .unwrap_or(NO_TYPE),
        };
        tops.push(top);
        if d.is_type {
            out.extend_from_slice(&node_hash(d.id, d.label).to_le_bytes());
            out.extend_from_slice(&top.to_le_bytes());
        }
    }
    out
}

/// One row of the table, as stored.
pub(crate) struct Links<'a> {
    pub(crate) types: &'a [u8],
    pub(crate) imports: &'a [u8],
    pub(crate) packages: &'a [u8],
    pub(crate) not_told: i64,
}

impl Links<'_> {
    /// Whether the file imports nothing, as one its pack failed on.
    pub(crate) fn no_imports(&self) -> bool {
        self.imports.is_empty() && self.packages.is_empty() && self.not_told == 0
    }

    /// Adds the row to what a stored file's main checksum covers.
    pub(crate) fn write(&self, w: &mut Writer) {
        w.bytes(self.types);
        w.bytes(self.imports);
        w.bytes(self.packages);
        w.0.extend_from_slice(&self.not_told.to_le_bytes());
    }

    /// The row's own checksum, seeded from the stored file's id, so a row under another file's id
    /// does not match.
    fn checksum(&self, blob_id: i64) -> i64 {
        let mut w = Writer::default();
        self.write(&mut w);
        checksum(&blob_id.to_le_bytes(), &w.0) as i64
    }

    /// Whether the row is one [`insert`] wrote for `blob_id`.
    fn check(&self, blob_id: i64, lck: i64) -> Result<(), Bad> {
        // The lengths come first: they bound what the checksum reads.
        if !self.types.len().is_multiple_of(TYPE_BYTES)
            || self.types.len() / TYPE_BYTES >= MAX_DEFINITIONS
        {
            return Err(Bad("the list of its types has a wrong length"));
        }
        let (imports, odd) = self.imports.as_chunks::<IMPORT_BYTES>();
        let (packages, odd_too) = self.packages.as_chunks::<IMPORT_BYTES>();
        if !odd.is_empty()
            || !odd_too.is_empty()
            || imports.len().saturating_add(packages.len()) > MAX_IMPORT_KEYS
        {
            return Err(Bad("the list of its imports has a wrong length"));
        }
        if self.checksum(blob_id) != lck {
            return Err(Bad("the checksum of its types and imports does not match"));
        }
        let sorted = |keys: &[[u8; IMPORT_BYTES]]| {
            keys.is_sorted_by(|a, b| u64::from_le_bytes(*a) < u64::from_le_bytes(*b))
        };
        if !sorted(imports) || !sorted(packages) {
            return Err(Bad("the list of its imports is not sorted"));
        }
        if u32::try_from(self.not_told).is_err() {
            return Err(Bad("the count of its imports not told is out of range"));
        }
        Ok(())
    }
}

/// The two import columns, as stored.
pub(crate) fn encode(keys: &ImportKeys) -> (Vec<u8>, Vec<u8>, i64) {
    let bytes = |hashes: &[u64]| hashes.iter().flat_map(|h| h.to_le_bytes()).collect();
    (
        bytes(&keys.nodes),
        bytes(&keys.namespaces),
        i64::from(keys.not_told),
    )
}

fn damaged(blob_id: i64, what: &str) -> IndexError {
    IndexError::Damaged {
        message: format!("stored file {blob_id}: {what}"),
    }
}

/// Writes the row of stored file `blob_id`, which is new.
pub(crate) fn insert(conn: &Connection, blob_id: i64, links: &Links<'_>) -> Result<(), IndexError> {
    let row = params![
        blob_id,
        links.types,
        links.imports,
        links.packages,
        links.not_told,
        links.checksum(blob_id)
    ];
    let written = conn
        .prepare_cached(
            "INSERT INTO links(blob_id, types, imports, packages, not_told, lck)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
        )?
        .execute(row);
    match written {
        Ok(_) => Ok(()),
        // The id is new, so a row that has it already is not one this code wrote.
        Err(e) if e.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation) => Err(
            damaged(blob_id, "the table of imports has a row for it already"),
        ),
        Err(e) => Err(e.into()),
    }
}

/// Calls `read` with the checked row of `row`, whose columns are the table's in order.
fn checked<T>(
    row: &rusqlite::Row<'_>,
    read: impl FnOnce(i64, &Links<'_>) -> T,
) -> Result<T, IndexError> {
    let blob_id: i64 = row.get(0).map_err(super::typed)?;
    let column = |n| {
        row.get_ref(n)?
            .as_blob()
            .map_err(|_| damaged(blob_id, "a list of types or imports holds another type"))
    };
    let links = Links {
        types: column(1)?,
        imports: column(2)?,
        packages: column(3)?,
        not_told: row.get(4).map_err(super::typed)?,
    };
    let lck = row.get(5).map_err(super::typed)?;
    links
        .check(blob_id, lck)
        .map_err(|Bad(what)| damaged(blob_id, what))?;
    Ok(read(blob_id, &links))
}

const COLUMNS: &str = "blob_id, types, imports, packages, not_told, lck";

/// Calls `read` with the row of stored file `blob_id`. A missing row is damage: every stored file
/// has one, those with no types and no imports too.
pub(crate) fn read<T>(
    conn: &Connection,
    blob_id: i64,
    read: impl FnOnce(&Links<'_>) -> T,
) -> Result<T, IndexError> {
    let mut stmt =
        conn.prepare_cached(&format!("SELECT {COLUMNS} FROM links WHERE blob_id = ?1"))?;
    let mut rows = stmt.query([blob_id])?;
    match rows.next()? {
        Some(row) => checked(row, |_, links| read(links)),
        None => Err(damaged(blob_id, "the table of imports has no row for it")),
    }
}

/// Checks every row, and that each stored file has one and no other row is there.
pub(crate) fn check_all(conn: &Connection) -> Result<(), IndexError> {
    let mut stmt = conn.prepare(&format!("SELECT {COLUMNS} FROM links"))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        checked(row, |_, _| ())?;
    }
    let odd: Option<i64> = conn.query_row(
        "SELECT coalesce(
             (SELECT b.blob_id FROM blobs b
              WHERE NOT EXISTS (SELECT 1 FROM links l WHERE l.blob_id = b.blob_id) LIMIT 1),
             (SELECT l.blob_id FROM links l
              WHERE NOT EXISTS (SELECT 1 FROM blobs b WHERE b.blob_id = l.blob_id) LIMIT 1))",
        [],
        |r| r.get(0),
    )?;
    match odd {
        None => Ok(()),
        Some(id) => Err(damaged(
            id,
            "the table of imports does not have one row for each stored file",
        )),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::extract::{Import, ImportKind, PackError};

    /// Keys as `n` imports would give, the last of them of a namespace, and one not told.
    pub(crate) fn imports(n: u64) -> ImportKeys {
        ImportKeys {
            nodes: (1..n).collect(),
            namespaces: vec![n],
            not_told: 1,
        }
    }

    /// Says what an import names by the first letter of its target.
    struct Told;

    impl LanguagePack for Told {
        fn name(&self) -> &'static str {
            "told"
        }
        fn version(&self) -> u32 {
            1
        }
        fn extensions(&self) -> &'static [&'static str] {
            &[]
        }
        fn extract(&self, _: &[u8]) -> Result<FileExtraction, PackError> {
            Ok(FileExtraction::new())
        }
        fn import_target(&self, _: &FileExtraction, import: &Import) -> Option<ImportTarget> {
            match import.target.split_at(1) {
                ("n", id) => Some(ImportTarget::Node {
                    id: id.to_owned(),
                    label: "L".to_owned(),
                }),
                ("s", name) => Some(ImportTarget::Namespace(name.to_owned())),
                _ => None,
            }
        }
    }

    fn keys(targets: impl Iterator<Item = String>) -> ImportKeys {
        let mut file = FileExtraction::new();
        file.imports = targets
            .map(|t| Import::new(t, ImportKind::Type, 0))
            .collect();
        ImportKeys::of(&Told, &file)
    }

    #[test]
    fn hashes_are_pinned() {
        // A change to either makes every stored key a wrong one: it needs a new schema version.
        let bytes = b"\x03\0\0\0t:A\x01\0\0\0A";
        assert_eq!(node_hash(b"t:A", b"A"), xxhash_rust::xxh3::xxh3_64(bytes));
        // The id and the label do not run together.
        assert_ne!(node_hash(b"ab", b"c"), node_hash(b"a", b"bc"));
        let found = keys(["ntA", "sacme"].map(str::to_owned).into_iter());
        assert_eq!(found.nodes, [node_hash(b"tA", b"L")]);
        assert_eq!(found.namespaces, [xxhash_rust::xxh3::xxh3_64(b"acme")]);
    }

    #[test]
    fn an_import_written_many_times_is_one_key() {
        let one = ["na", "nb", "sa", "?", "na", "sa", "?"].map(str::to_owned);
        let found = keys(one.into_iter());
        assert_eq!(
            (found.nodes.len(), found.namespaces.len(), found.not_told),
            (2, 1, 2)
        );
        assert!(found.nodes.is_sorted());
        // Far more copies than there may be keys, with new ones in between.
        let many = (0..400_000).map(|i| format!("n{}", if i % 2 == 0 { 0 } else { i % 5_000 }));
        let found = keys(many);
        assert_eq!((found.nodes.len(), found.not_told), (2_501, 0));
    }

    #[test]
    fn imports_past_the_limit_are_not_told() {
        let over = |nodes: usize, namespaces: usize| {
            let nodes = (0..nodes).map(|i| format!("n{i}"));
            let found = keys(nodes.chain((0..namespaces).map(|i| format!("s{i}"))));
            (found.nodes.len(), found.namespaces.len(), found.not_told)
        };
        assert_eq!(over(65_536, 0), (65_536, 0, 0));
        assert_eq!(over(65_530, 10), (65_530, 6, 4));
        assert_eq!(over(65_540, 2), (65_536, 0, 6));
    }

    #[test]
    fn a_type_is_stored_with_its_top_level_type() {
        let d = |id: &'static str, is_type, parent| Declared {
            id: id.as_bytes(),
            label: id.as_bytes(),
            is_type,
            parent,
        };
        let stored = type_keys(
            [
                d("f", false, None),
                d("in-f", true, Some(0)),
                d("A", true, None),
                d("A#m", false, Some(2)),
                d("A$1L", true, Some(3)),
                d("A$1L$M", true, Some(4)),
                d("B", true, None),
                // Not an earlier definition: damage, found when the file is read.
                d("odd", true, Some(9)),
                d("odd too", true, Some(-1)),
            ]
            .into_iter(),
        );
        let entry = |id: &str, top: u32| {
            let mut out = node_hash(id.as_bytes(), id.as_bytes())
                .to_le_bytes()
                .to_vec();
            out.extend_from_slice(&top.to_le_bytes());
            out
        };
        let expected = [
            entry("in-f", NO_TYPE),
            entry("A", 2),
            entry("A$1L", 2),
            entry("A$1L$M", 2),
            entry("B", 6),
            entry("odd", NO_TYPE),
            entry("odd too", NO_TYPE),
        ];
        assert_eq!(stored, expected.concat());
    }

    #[test]
    fn a_row_that_was_not_written_so_is_refused() {
        let bytes =
            |keys: &[u64]| -> Vec<u8> { keys.iter().flat_map(|k| k.to_le_bytes()).collect() };
        let refused = |types: &[u8], imports: &[u8], packages: &[u8]| {
            let links = Links {
                types,
                imports,
                packages,
                not_told: 0,
            };
            // Under a checksum that matches, so only the check in question can tell.
            links.check(7, links.checksum(7)).is_err()
        };
        assert!(!refused(&[0; 24], &bytes(&[1, 300]), &bytes(&[0])));
        assert!(refused(&[0; 23], &[], &[]));
        assert!(refused(&[], &[0; 7], &[]) && refused(&[], &[], &[0; 9]));
        assert!(refused(&[], &bytes(&[300, 1]), &[]) && refused(&[], &[], &bytes(&[2, 2])));
        let most: Vec<u64> = (0..MAX_IMPORT_KEYS as u64).collect();
        assert!(!refused(&[], &bytes(&most), &[]));
        assert!(refused(&[], &bytes(&most), &bytes(&[1])));
        for not_told in [-1, i64::MIN, 1 << 32] {
            let links = Links {
                types: &[],
                imports: &[],
                packages: &[],
                not_told,
            };
            assert!(links.check(7, links.checksum(7)).is_err(), "{not_told}");
        }
        // The checksum covers each column and the file's id.
        let row = |not_told| Links {
            types: &[1; 12],
            imports: &[2; 8],
            packages: &[3; 8],
            not_told,
        };
        let lck = row(4).checksum(7);
        assert!(row(4).check(7, lck).is_ok());
        assert!(row(4).check(8, lck).is_err() && row(5).check(7, lck).is_err());
        let moved = Links {
            imports: &[3; 8],
            packages: &[2; 8],
            ..row(4)
        };
        assert!(moved.check(7, lck).is_err());
    }
}
