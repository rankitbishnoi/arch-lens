//! Writing one file's result as a blob row and its definition rows, and reading it back with its
//! checksum checked.

use std::collections::{HashMap, HashSet};

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension as _, params};

use crate::extract::{
    BodyHash, Definition, DefinitionKind, FileExtraction, LanguagePack, PackError, Visibility,
};

use super::call_names::CallNames;
use super::encode::{
    Bad, Extras, MAX_ARGUMENTS, Writer, checksum, decode_supertypes, encode_supertypes,
};
use super::links::{self, Declared, ImportKeys, Links, type_keys};
use super::schema::{MAX_DEFINITIONS, POSITION_BITS};
use super::{IndexError, StoredOutcome, tokens};

/// Blob ids from this up would push a definition's key range past `i64`.
pub(crate) const MAX_BLOB_ID: i64 = (1 << (63 - POSITION_BITS)) - 1;

/// What a blob row is stored under (decision log 24).
#[derive(Debug, Clone, Copy)]
pub(crate) struct BlobKey<'a> {
    /// The git blob id's 20 bytes.
    pub(crate) hash: &'a [u8],
    pub(crate) pack: &'a str,
    pub(crate) pack_version: u32,
    pub(crate) format_version: u32,
}

/// What a file's pack says about it besides the extraction, stored with it.
#[derive(Debug, Clone, Default)]
pub(crate) struct PackKeys {
    /// The names it calls.
    pub(crate) names: CallNames,
    /// What it imports.
    pub(crate) imports: ImportKeys,
}

impl PackKeys {
    pub(crate) fn of(pack: &dyn LanguagePack, file: &FileExtraction) -> Self {
        PackKeys {
            names: CallNames::of(pack, file),
            imports: ImportKeys::of(pack, file),
        }
    }
}

/// The id of the blob row stored under `key`, if there is one.
pub(crate) fn lookup(conn: &Connection, key: BlobKey<'_>) -> Result<Option<i64>, IndexError> {
    conn.prepare_cached(
        "SELECT blob_id FROM blobs
             WHERE hash = ?1 AND pack = ?2 AND pack_version = ?3 AND format_version = ?4",
    )?
    .query_row(
        params![key.hash, key.pack, key.pack_version, key.format_version],
        |r| r.get(0),
    )
    .optional()
    .map_err(super::typed)
}

/// WAL bytes per byte of a definition's text (id, label, signature, pack kind, visibility,
/// supertypes), as a fraction: the id is stored in the row, in the id index and in the
/// text-search table. Measured at up to 3.2 for ids of many words.
pub(crate) const TEXT_FACTOR: (u64, u64) = (13, 4);

/// WAL bytes per definition row on top of its text, its number columns included: one page. In an index that already holds
/// many definitions, a row whose id and label land far from the last one dirties about a page
/// of the id or label index (measured 3.7 KB a definition with names spread at random, against
/// 170 B in an empty index), and SQLite writes every dirtied page whole.
pub(crate) const ROW_BYTES: u64 = 4096;

/// WAL bytes per blob row on top of its `extras`: one page, for the row and its unique key.
pub(crate) const BLOB_BYTES: u64 = 4096;

/// WAL bytes for each name a file calls: one page. The rows are sorted by the name's hash, so
/// each lands on a page of its own (measured 1.8 KiB a row at a million rows). A row that splits a
/// full page writes four; pages are seldom full, so commits are not sized by that.
pub(crate) const NAME_BYTES: u64 = 4096;

/// WAL bytes for a file's row of types and imports on top of its keys: one page. New rows go at the
/// end of the table and share pages; deleted ones can each be on a page of its own.
pub(crate) const LINK_BYTES: u64 = 4096;

/// An id or label at least this long no longer fits in its index's page with its key, and
/// SQLite moves the rest to an overflow page of its own: about 4 KiB of WAL more per entry.
pub(crate) const OVERFLOW_AT: u64 = 900;

/// WAL bytes for one index entry that overflows, on top of its text.
pub(crate) const OVERFLOW_BYTES: u64 = 4096;

/// What one indexed text column (id or label) adds when it overflows.
fn overflow(len: u64) -> u64 {
    if len >= OVERFLOW_AT {
        OVERFLOW_BYTES + len
    } else {
        0
    }
}

/// Roughly how many bytes of write-ahead log storing `outcome` writes, from its text and a page
/// per definition: what commits are sized by. The constants are measured. One file at a time,
/// stored or deleted, every case wrote less than this. A commit of many small files with names
/// spread at random through an index of a million definitions wrote up to 1.3 times it (about
/// 21 MiB for 16 MiB), since each commit also rewrites inner index and text-search pages that
/// no per-definition charge expresses; far under the 128 MB trigger.
///
/// One file's rows are never split across commits (decision log O9n), so a file estimated over
/// the commit size is still written, and later deleted, in one commit of its own. A crafted
/// file with very many definitions can then push the write-ahead log past its 256 MB bound for
/// a moment (the names it calls add about 64 MiB at most, see [`MAX_NAMES`](super::call_names::MAX_NAMES)): 60,000 definitions with spread names wrote 50 MiB when stored and 174 MiB when
/// deleted, in an index of a million definitions, and both grow with the index. A cap on
/// definitions per file, not built yet, closes this.
pub(crate) fn wal_estimate(outcome: Result<&FileExtraction, &PackError>, keys: &PackKeys) -> u64 {
    let x = match outcome {
        Ok(x) => x,
        Err(e) => return BLOB_BYTES + LINK_BYTES + e.message.len() as u64,
    };
    let mut text = 0u64;
    let mut overflows = 0u64;
    for d in &x.definitions {
        text += (d.id.len() + d.label.len() + d.signature.len() + d.pack_kind.len()) as u64;
        text += d.visibility_text.len() as u64;
        text += d
            .supertypes
            .iter()
            .map(|t| t.name.len() as u64 + 8)
            .sum::<u64>();
        overflows += overflow(d.id.len() as u64) + overflow(d.label.len() as u64);
    }
    // The namespace is stored twice: in the extras and in its summary column.
    let mut extras = x.namespace.as_ref().map_or(0, |n| 2 * n.len() as u64);
    for i in &x.imports {
        extras += (i.target.len() + i.binds.as_ref().map_or(0, String::len)) as u64 + 16;
    }
    for c in &x.calls {
        extras += (c.name.len() + c.receiver.as_ref().map_or(0, String::len)) as u64 + 28;
        extras += c
            .receiver_type
            .as_ref()
            .map_or(0, |t| t.name.len() as u64 + 8);
        extras += c
            .arguments
            .iter()
            .map(|a| a.as_ref().map_or(1, |t| t.name.len() as u64 + 8))
            .sum::<u64>();
    }
    for p in &x.problems {
        extras += p.message.len() as u64 + 24;
    }
    let types = x.definitions.iter();
    let types = types.filter(|d| d.kind == DefinitionKind::Type).count();
    let links = types * links::TYPE_BYTES + keys.imports.len() * links::IMPORT_BYTES;
    BLOB_BYTES
        + LINK_BYTES
        + links as u64
        + extras
        + text * TEXT_FACTOR.0 / TEXT_FACTOR.1
        + overflows
        + x.definitions.len() as u64 * ROW_BYTES
        + keys.names.rows().len() as u64 * (NAME_BYTES + CallNames::ENTRY as u64)
}

/// One definition row, as stored.
struct Row<'a> {
    id: &'a [u8],
    kind: i64,
    pack_kind: &'a [u8],
    label: &'a [u8],
    parent_ord: Option<i64>,
    start: i64,
    end: i64,
    signature: &'a [u8],
    visibility: i64,
    visibility_text: &'a [u8],
    body_hash: Option<&'a [u8]>,
    supertypes: &'a [u8],
    generated_members: i64,
}

/// The bytes the checksum covers: the blob row's fields, its row of types and imports, then every definition row in order,
/// each field with its length.
fn checksum_bytes<'a>(
    key: BlobKey<'_>,
    def_count: i64,
    extras: &[u8],
    names: &[u8],
    links: &Links<'_>,
    rows: impl Iterator<Item = Row<'a>>,
) -> Vec<u8> {
    let mut w = Writer::default();
    w.bytes(key.hash);
    w.str(key.pack);
    w.u32(key.pack_version);
    w.u32(key.format_version);
    w.0.extend_from_slice(&def_count.to_le_bytes());
    w.bytes(extras);
    w.bytes(names);
    links.write(&mut w);
    for row in rows {
        w.bytes(row.id);
        w.0.extend_from_slice(&row.kind.to_le_bytes());
        w.bytes(row.pack_kind);
        w.bytes(row.label);
        match row.parent_ord {
            Some(p) => {
                w.u8(1);
                w.0.extend_from_slice(&p.to_le_bytes());
            }
            None => w.u8(0),
        }
        w.0.extend_from_slice(&row.start.to_le_bytes());
        w.0.extend_from_slice(&row.end.to_le_bytes());
        w.bytes(row.signature);
        w.0.extend_from_slice(&row.visibility.to_le_bytes());
        w.bytes(row.visibility_text);
        w.opt_bytes(row.body_hash);
        w.bytes(row.supertypes);
        w.0.extend_from_slice(&row.generated_members.to_le_bytes());
    }
    w.0
}

/// What a summary of a list reads for one stored file, without its definition rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Counts<'a> {
    pub(crate) types: i64,
    pub(crate) callables: i64,
    pub(crate) namespace: Option<&'a str>,
}

impl<'a> Counts<'a> {
    /// The counts of an extraction; a file the pack failed on has none.
    fn of(definitions: &[Definition], namespace: Option<&'a str>) -> Self {
        let (mut types, mut callables) = (0, 0);
        for d in definitions {
            match d.kind {
                DefinitionKind::Type => types += 1,
                DefinitionKind::Callable => callables += 1,
            }
        }
        Counts {
            types,
            callables,
            namespace,
        }
    }
}

/// The checksum of a stored file's summary columns, seeded like its main checksum, so a summary
/// can be checked without reading the definition rows the main checksum covers.
pub(crate) fn summary_checksum(hash: &[u8], counts: Counts<'_>) -> i64 {
    let mut w = Writer::default();
    w.bytes(hash);
    w.0.extend_from_slice(&counts.types.to_le_bytes());
    w.0.extend_from_slice(&counts.callables.to_le_bytes());
    w.opt_bytes(counts.namespace.map(str::as_bytes));
    checksum(hash, &w.0) as i64
}

fn kind_code(kind: DefinitionKind) -> i64 {
    match kind {
        DefinitionKind::Type => 0,
        DefinitionKind::Callable => 1,
    }
}

fn visibility_code(visibility: Visibility) -> i64 {
    match visibility {
        Visibility::Public => 0,
        Visibility::Restricted => 1,
        Visibility::Private => 2,
    }
}

/// The definitions of an extraction with each parent as a position, or the reason they cannot
/// be stored.
fn positions(definitions: &[Definition]) -> Result<Vec<Option<i64>>, PackError> {
    if definitions.len() >= MAX_DEFINITIONS {
        return Err(PackError::new(format!(
            "the file has {} definitions; the index stores at most {}",
            definitions.len(),
            MAX_DEFINITIONS - 1
        )));
    }
    let mut seen: HashMap<&str, i64> = HashMap::with_capacity(definitions.len());
    let mut out = Vec::with_capacity(definitions.len());
    for (ord, d) in definitions.iter().enumerate() {
        let parent = match &d.parent {
            None => None,
            // Core keeps a parent only when it is an earlier definition of the same file, so
            // this is not reached from `extract_entry`; refuse rather than lose the link.
            Some(p) => Some(*seen.get(p.as_str()).ok_or_else(|| {
                PackError::new(format!(
                    "definition {:?} names a parent that is not an earlier definition",
                    d.id
                ))
            })?),
        };
        out.push(parent);
        seen.insert(&d.id, ord as i64);
    }
    Ok(out)
}

/// Refuses a file with more call arguments than can be read back.
fn few_arguments(x: &FileExtraction) -> Result<(), PackError> {
    let arguments: usize = x.calls.iter().map(|c| c.arguments.len()).sum();
    if arguments > MAX_ARGUMENTS {
        return Err(PackError::new(format!(
            "the file's calls have {arguments} arguments; the index stores at most {MAX_ARGUMENTS}"
        )));
    }
    Ok(())
}

/// Stores one file's result under `key`, with what its pack says of it, and returns the blob row's id. When another run stored
/// the same key first, its row is kept and its id returned.
pub(crate) fn insert(
    conn: &Connection,
    key: BlobKey<'_>,
    outcome: Result<&FileExtraction, &PackError>,
    keys: &PackKeys,
) -> Result<i64, IndexError> {
    let empty: &[Definition] = &[];
    let none = PackKeys::default();
    let (definitions, parents, extras, namespace, keys) = match outcome {
        Ok(x) => match few_arguments(x).and_then(|()| positions(&x.definitions)) {
            Ok(parents) => (
                &x.definitions[..],
                parents,
                Extras::of(x),
                x.namespace.as_deref(),
                keys,
            ),
            Err(e) => (empty, Vec::new(), Extras::Failed(e), None, &none),
        },
        Err(e) => (empty, Vec::new(), Extras::Failed(e.clone()), None, &none),
    };
    let counts = Counts::of(definitions, namespace);
    let sck = summary_checksum(key.hash, counts);
    let extras = extras.encode();
    let names = &keys.names;
    let name_list = names.encode();
    let types = type_keys(
        definitions
            .iter()
            .zip(&parents)
            .map(|(d, parent)| Declared {
                id: d.id.as_bytes(),
                label: d.label.as_bytes(),
                is_type: d.kind == DefinitionKind::Type,
                parent: *parent,
            }),
    );
    let (imports, packages, not_told) = links::encode(&keys.imports);
    let links = Links {
        types: &types,
        imports: &imports,
        packages: &packages,
        not_told,
    };
    let supertypes: Vec<Vec<u8>> = definitions
        .iter()
        .map(|d| encode_supertypes(&d.supertypes))
        .collect();
    let body_hashes: Vec<Option<String>> = definitions
        .iter()
        .map(|d| d.body_hash.map(|h| h.to_string()))
        .collect();
    let def_count = definitions.len() as i64;
    let rows = definitions.iter().enumerate().map(|(i, d)| Row {
        id: d.id.as_bytes(),
        kind: kind_code(d.kind),
        pack_kind: d.pack_kind.as_bytes(),
        label: d.label.as_bytes(),
        parent_ord: parents[i],
        start: i64::from(d.lines.start),
        end: i64::from(d.lines.end),
        signature: d.signature.as_bytes(),
        visibility: visibility_code(d.visibility),
        visibility_text: d.visibility_text.as_bytes(),
        body_hash: body_hashes[i].as_deref().map(str::as_bytes),
        supertypes: &supertypes[i],
        generated_members: i64::from(d.generated_members),
    });
    let ck = checksum(
        key.hash,
        &checksum_bytes(key, def_count, &extras, &name_list, &links, rows),
    ) as i64;

    let inserted = conn
        .prepare_cached(
            "INSERT INTO blobs(hash, pack, pack_version, format_version, def_count, extras, ck,
                               types, callables, namespace, sck, call_names)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12) ON CONFLICT DO NOTHING",
        )?
        .execute(params![
            key.hash,
            key.pack,
            key.pack_version,
            key.format_version,
            def_count,
            extras,
            ck,
            counts.types,
            counts.callables,
            counts.namespace,
            sck,
            name_list
        ])?;
    if inserted == 0 {
        return lookup(conn, key)?
            .ok_or_else(|| super::invariant("a blob row was neither inserted nor found"));
    }
    let blob_id = conn.last_insert_rowid();
    if !(0..MAX_BLOB_ID).contains(&blob_id) {
        return Err(damaged(blob_id, "the id is out of range"));
    }
    let mut insert_name =
        conn.prepare_cached("INSERT INTO call_names(h, blob_id) VALUES(?1, ?2)")?;
    for h in names.rows() {
        // The id is new, so a row that has it already is not one this code wrote.
        insert_name
            .execute(params![h, blob_id])
            .map_err(|e| match e.sqlite_error_code() {
                Some(rusqlite::ErrorCode::ConstraintViolation) => {
                    damaged(blob_id, "the table of names has a row for it already")
                }
                _ => e.into(),
            })?;
    }
    links::insert(conn, blob_id, &links)?;
    let mut insert_def = conn.prepare_cached(
        "INSERT INTO defs(k, id, kind, pack_kind, label, parent_ord, start, end, signature,
                          visibility, visibility_text, body_hash, supertypes, generated_members)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
    )?;
    let mut insert_fts = conn.prepare_cached("INSERT INTO fts(rowid, tokens) VALUES(?1, ?2)")?;
    for (i, d) in definitions.iter().enumerate() {
        let k = (blob_id << POSITION_BITS) | i as i64;
        insert_def.execute(params![
            k,
            d.id,
            kind_code(d.kind),
            d.pack_kind,
            d.label,
            parents[i],
            d.lines.start,
            d.lines.end,
            d.signature,
            visibility_code(d.visibility),
            d.visibility_text,
            body_hashes[i],
            supertypes[i],
            d.generated_members,
        ])?;
        insert_fts.execute(params![
            k,
            tokens::definition_words(&d.id, &d.label).join(" ")
        ])?;
    }
    Ok(blob_id)
}

/// A blob read back.
#[derive(Debug, Clone)]
pub(crate) struct Loaded {
    pub(crate) hash: Vec<u8>,
    pub(crate) pack: String,
    pub(crate) pack_version: u32,
    pub(crate) format_version: u32,
    pub(crate) outcome: StoredOutcome,
    /// The names it calls. Its rows in `call_names` are checked against them.
    pub(crate) names: CallNames,
    /// Roughly the bytes read for it: its extras, and each definition row's text and a fixed
    /// cost.
    pub(crate) bytes: usize,
}

/// The blob ids a connection has checked, so each is checked once per connection.
#[derive(Debug, Default)]
pub(crate) struct Checked(HashSet<i64>);

/// The most blob ids remembered; past it the set starts again, so memory stays bounded and a
/// blob is at worst checked again.
const CHECKED_CAP: usize = 1 << 20;

impl Checked {
    fn contains(&self, blob_id: i64) -> bool {
        self.0.contains(&blob_id)
    }

    fn insert(&mut self, blob_id: i64) {
        if self.0.len() >= CHECKED_CAP {
            self.0.clear();
        }
        self.0.insert(blob_id);
    }
}

fn damaged(blob_id: i64, what: impl std::fmt::Display) -> IndexError {
    IndexError::Damaged {
        message: format!("stored file {blob_id}: {what}"),
    }
}

fn bad(blob_id: i64) -> impl Fn(Bad) -> IndexError {
    move |Bad(what)| damaged(blob_id, what)
}

fn bytes<'a>(value: ValueRef<'a>, blob_id: i64) -> Result<&'a [u8], IndexError> {
    match value {
        ValueRef::Text(b) | ValueRef::Blob(b) => Ok(b),
        _ => Err(damaged(blob_id, "a text column holds another type")),
    }
}

fn opt_bytes<'a>(value: ValueRef<'a>, blob_id: i64) -> Result<Option<&'a [u8]>, IndexError> {
    match value {
        ValueRef::Null => Ok(None),
        other => bytes(other, blob_id).map(Some),
    }
}

fn int(value: ValueRef<'_>, blob_id: i64) -> Result<i64, IndexError> {
    match value {
        ValueRef::Integer(i) => Ok(i),
        _ => Err(damaged(blob_id, "an integer column holds another type")),
    }
}

fn opt_int(value: ValueRef<'_>, blob_id: i64) -> Result<Option<i64>, IndexError> {
    match value {
        ValueRef::Null => Ok(None),
        other => int(other, blob_id).map(Some),
    }
}

fn text(b: &[u8], blob_id: i64) -> Result<String, IndexError> {
    std::str::from_utf8(b)
        .map(str::to_owned)
        .map_err(|_| damaged(blob_id, "text is not UTF-8"))
}

fn u32_of(v: i64, blob_id: i64) -> Result<u32, IndexError> {
    u32::try_from(v).map_err(|_| damaged(blob_id, "a number is out of range"))
}

/// Owned copies of one definition row, read as bytes.
struct OwnedRow {
    k: i64,
    id: Vec<u8>,
    kind: i64,
    pack_kind: Vec<u8>,
    label: Vec<u8>,
    parent_ord: Option<i64>,
    start: i64,
    end: i64,
    signature: Vec<u8>,
    visibility: i64,
    visibility_text: Vec<u8>,
    body_hash: Option<Vec<u8>>,
    supertypes: Vec<u8>,
    generated_members: i64,
}

impl OwnedRow {
    /// Its size with its text.
    fn bytes(&self) -> usize {
        std::mem::size_of::<OwnedRow>()
            + self.id.len()
            + self.pack_kind.len()
            + self.label.len()
            + self.signature.len()
            + self.visibility_text.len()
            + self.supertypes.len()
    }

    fn row(&self) -> Row<'_> {
        Row {
            id: &self.id,
            kind: self.kind,
            pack_kind: &self.pack_kind,
            label: &self.label,
            parent_ord: self.parent_ord,
            start: self.start,
            end: self.end,
            signature: &self.signature,
            visibility: self.visibility,
            visibility_text: &self.visibility_text,
            body_hash: self.body_hash.as_deref(),
            supertypes: &self.supertypes,
            generated_members: self.generated_members,
        }
    }
}

/// Reads blob `blob_id` and its definitions. The checksum is checked when `checked` does not
/// hold the blob yet; a mismatch, or rows that do not fit the blob, are
/// [`IndexError::Damaged`]. `None` when there is no such blob.
pub(crate) fn load(
    conn: &Connection,
    blob_id: i64,
    checked: &mut Checked,
) -> Result<Option<Loaded>, IndexError> {
    if !(0..MAX_BLOB_ID).contains(&blob_id) {
        return Err(damaged(blob_id, "the id is out of range"));
    }
    let mut blob_stmt = conn.prepare_cached(
        "SELECT hash, pack, pack_version, format_version, def_count, extras, ck,
                types, callables, namespace, sck, call_names
         FROM blobs WHERE blob_id = ?1",
    )?;
    let mut blob_rows = blob_stmt.query([blob_id])?;
    let Some(row) = blob_rows.next()? else {
        return Ok(None);
    };
    let hash = bytes(row.get_ref(0)?, blob_id)?.to_vec();
    let pack_bytes = bytes(row.get_ref(1)?, blob_id)?.to_vec();
    let pack_version = int(row.get_ref(2)?, blob_id)?;
    let format_version = int(row.get_ref(3)?, blob_id)?;
    let def_count = int(row.get_ref(4)?, blob_id)?;
    let extras = bytes(row.get_ref(5)?, blob_id)?.to_vec();
    let ck = int(row.get_ref(6)?, blob_id)?;
    let types = int(row.get_ref(7)?, blob_id)?;
    let callables = int(row.get_ref(8)?, blob_id)?;
    let namespace = opt_bytes(row.get_ref(9)?, blob_id)?
        .map(|b| text(b, blob_id))
        .transpose()?;
    let sck = int(row.get_ref(10)?, blob_id)?;
    let name_list = bytes(row.get_ref(11)?, blob_id)?.to_vec();
    drop(blob_rows);

    if !(0..MAX_DEFINITIONS as i64).contains(&def_count) {
        return Err(damaged(blob_id, "the definition count is out of range"));
    }
    let low = blob_id << POSITION_BITS;
    let mut defs_stmt = conn.prepare_cached(
        "SELECT k, id, kind, pack_kind, label, parent_ord, start, end, signature, visibility,
                visibility_text, body_hash, supertypes, generated_members
         FROM defs WHERE k >= ?1 AND k < ?2 ORDER BY k",
    )?;
    let mut rows = Vec::new();
    let mut found = defs_stmt.query(params![low, low + (1 << POSITION_BITS)])?;
    while let Some(r) = found.next()? {
        if rows.len() as i64 >= def_count {
            return Err(damaged(blob_id, "more definition rows than the blob says"));
        }
        rows.push(OwnedRow {
            k: int(r.get_ref(0)?, blob_id)?,
            id: bytes(r.get_ref(1)?, blob_id)?.to_vec(),
            kind: int(r.get_ref(2)?, blob_id)?,
            pack_kind: bytes(r.get_ref(3)?, blob_id)?.to_vec(),
            label: bytes(r.get_ref(4)?, blob_id)?.to_vec(),
            parent_ord: opt_int(r.get_ref(5)?, blob_id)?,
            start: int(r.get_ref(6)?, blob_id)?,
            end: int(r.get_ref(7)?, blob_id)?,
            signature: bytes(r.get_ref(8)?, blob_id)?.to_vec(),
            visibility: int(r.get_ref(9)?, blob_id)?,
            visibility_text: bytes(r.get_ref(10)?, blob_id)?.to_vec(),
            body_hash: opt_bytes(r.get_ref(11)?, blob_id)?.map(<[u8]>::to_vec),
            supertypes: bytes(r.get_ref(12)?, blob_id)?.to_vec(),
            generated_members: int(r.get_ref(13)?, blob_id)?,
        });
    }
    drop(found);
    if rows.len() as i64 != def_count {
        return Err(damaged(blob_id, "fewer definition rows than the blob says"));
    }
    if rows.iter().enumerate().any(|(i, r)| r.k != low + i as i64) {
        return Err(damaged(blob_id, "definition keys are not consecutive"));
    }

    let bytes = extras.len() + name_list.len() + rows.iter().map(OwnedRow::bytes).sum::<usize>();
    let pack_version = u32_of(pack_version, blob_id)?;
    let format_version = u32_of(format_version, blob_id)?;
    let pack = text(&pack_bytes, blob_id)?;
    // Only looked at when the file is checked.
    let mut has_imports = false;
    let first = !checked.contains(blob_id);
    if first {
        let key = BlobKey {
            hash: &hash,
            pack: &pack,
            pack_version,
            format_version,
        };
        // Read only here: nothing in what is returned comes from the row.
        let (computed, same_types, no_imports) = links::read(conn, blob_id, |links| {
            let rows = || rows.iter().map(OwnedRow::row);
            let bytes = checksum_bytes(key, def_count, &extras, &name_list, links, rows());
            let types = type_keys(rows().map(|r| Declared {
                id: r.id,
                label: r.label,
                is_type: r.kind == kind_code(DefinitionKind::Type),
                parent: r.parent_ord,
            }));
            (
                checksum(&hash, &bytes),
                types == links.types,
                links.no_imports(),
            )
        })?;
        if computed as i64 != ck {
            return Err(damaged(blob_id, "the checksum does not match"));
        }
        if !same_types {
            return Err(damaged(
                blob_id,
                "the list of its types does not match the definitions",
            ));
        }
        has_imports = !no_imports;
        let stored = Counts {
            types,
            callables,
            namespace: namespace.as_deref(),
        };
        if summary_checksum(&hash, stored) != sck {
            return Err(damaged(blob_id, "the summary checksum does not match"));
        }
    }

    let names = CallNames::decode(&name_list).map_err(bad(blob_id))?;
    let outcome = match Extras::decode(&extras).map_err(bad(blob_id))? {
        Extras::Failed(error) => {
            if def_count != 0 {
                return Err(damaged(blob_id, "a failed file has definitions"));
            }
            if !names.rows().is_empty() {
                return Err(damaged(blob_id, "a failed file calls names"));
            }
            if has_imports {
                return Err(damaged(blob_id, "a failed file has imports"));
            }
            StoredOutcome::Failed(error)
        }
        Extras::Extracted {
            namespace,
            imports,
            calls,
            problems,
        } => {
            let mut definitions: Vec<Definition> = Vec::with_capacity(rows.len());
            for (ord, r) in rows.iter().enumerate() {
                let parent = match r.parent_ord {
                    None => None,
                    Some(p) if (0..ord as i64).contains(&p) => {
                        Some(definitions[p as usize].id.clone())
                    }
                    Some(_) => {
                        return Err(damaged(blob_id, "a parent is not an earlier definition"));
                    }
                };
                definitions.push(Definition {
                    id: text(&r.id, blob_id)?,
                    kind: match r.kind {
                        0 => DefinitionKind::Type,
                        1 => DefinitionKind::Callable,
                        _ => return Err(damaged(blob_id, "unknown definition kind")),
                    },
                    pack_kind: text(&r.pack_kind, blob_id)?,
                    label: text(&r.label, blob_id)?,
                    parent,
                    lines: u32_of(r.start, blob_id)?..u32_of(r.end, blob_id)?,
                    signature: text(&r.signature, blob_id)?,
                    visibility: match r.visibility {
                        0 => Visibility::Public,
                        1 => Visibility::Restricted,
                        2 => Visibility::Private,
                        _ => return Err(damaged(blob_id, "unknown visibility")),
                    },
                    visibility_text: text(&r.visibility_text, blob_id)?,
                    body_hash: match &r.body_hash {
                        None => None,
                        Some(b) => Some(
                            text(b, blob_id)?
                                .parse::<BodyHash>()
                                .map_err(|_| damaged(blob_id, "a body hash cannot be read"))?,
                        ),
                    },
                    supertypes: decode_supertypes(&r.supertypes).map_err(bad(blob_id))?,
                    generated_members: match r.generated_members {
                        0 => false,
                        1 => true,
                        _ => return Err(damaged(blob_id, "unknown generated-members value")),
                    },
                });
            }
            StoredOutcome::Extracted(FileExtraction {
                namespace,
                definitions,
                imports,
                calls,
                problems,
            })
        }
    };
    // The summary columns must say what the rows and extras say: a summary reads them alone.
    let expected = match &outcome {
        StoredOutcome::Extracted(x) => Counts::of(&x.definitions, x.namespace.as_deref()),
        StoredOutcome::Failed(_) => Counts::of(&[], None),
    };
    let stored = Counts {
        types,
        callables,
        namespace: namespace.as_deref(),
    };
    if stored != expected {
        return Err(damaged(
            blob_id,
            "the summary columns do not match the definitions",
        ));
    }
    // Only now: a file refused by any check above is checked again the next time.
    if first {
        checked.insert(blob_id);
    }
    Ok(Some(Loaded {
        hash,
        pack,
        pack_version,
        format_version,
        outcome,
        names,
        bytes,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::FORMAT_VERSION;

    fn scratch(name: &str) -> (std::path::PathBuf, Connection) {
        let dir = std::env::temp_dir().join(format!(
            "arch-core-index-store-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let conn = super::super::schema::open(&dir.join("t.sqlite"), true).unwrap();
        (dir, conn)
    }

    #[test]
    fn stored_checksum_is_pinned() {
        let (dir, conn) = scratch("pin");
        let hash: Vec<u8> = (1..=20).collect();
        let key = BlobKey {
            hash: &hash,
            pack: "toy",
            pack_version: 3,
            format_version: 1,
        };
        let mut x = FileExtraction::new().with_namespace("acme");
        x.definitions.push(
            Definition::new(
                "t:A",
                DefinitionKind::Type,
                "class",
                "A",
                0..9,
                "class A",
                Visibility::Public,
            )
            .with_supertypes(vec![crate::extract::TypeRef::resolved("B")])
            .with_generated_members(),
        );
        x.definitions.push(
            Definition::new(
                "t:A#m",
                DefinitionKind::Callable,
                "method",
                "m",
                1..3,
                "m()",
                Visibility::Private,
            )
            .with_parent("t:A")
            .with_visibility_text("private")
            .with_body_hash(BodyHash::of(b"{}")),
        );
        let names = CallNames::decode(&[5i64.to_le_bytes(), 9i64.to_le_bytes()].concat()).unwrap();
        let keys = PackKeys {
            names: names.clone(),
            imports: links::tests::imports(3),
        };
        let id = insert(&conn, key, Ok(&x), &keys).unwrap();
        let ck: i64 = conn
            .query_row("SELECT ck FROM blobs WHERE blob_id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap();
        // A regression pin over the whole layout `checksum_bytes` builds: any change to it
        // makes every stored index read as damaged, so it needs a new schema version.
        assert_eq!(format!("{:016x}", ck as u64), "f4dbbbc4ed809cb9");
        let loaded = load(&conn, id, &mut Checked::default()).unwrap().unwrap();
        assert_eq!(loaded.outcome, StoredOutcome::Extracted(x));
        assert_eq!(loaded.names, names);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn more_call_arguments_than_can_be_read_back_are_refused() {
        let (dir, conn) = scratch("arguments");
        let store = |n: usize, hash: u8| {
            let mut x = FileExtraction::new();
            for arguments in [n / 2, n - n / 2] {
                x.calls.push(
                    crate::extract::CallSite::new("f", 0, 0).with_arguments(vec![None; arguments]),
                );
            }
            let hash = [hash; 20];
            let key = BlobKey {
                hash: &hash,
                pack: "toy",
                pack_version: 1,
                format_version: FORMAT_VERSION,
            };
            // The same rows, written past the check, cannot be read back either.
            let decoded = Extras::decode(&Extras::of(&x).encode());
            let id = insert(&conn, key, Ok(&x), &PackKeys::default()).unwrap();
            let loaded = load(&conn, id, &mut Checked::default()).unwrap().unwrap();
            (loaded.outcome, decoded.is_ok())
        };
        let (kept, decoded) = store(MAX_ARGUMENTS, 1);
        assert!(matches!(kept, StoredOutcome::Extracted(_)) && decoded);
        let (refused, decoded) = store(MAX_ARGUMENTS + 1, 2);
        assert!(!decoded);
        let StoredOutcome::Failed(e) = refused else {
            panic!("kept too many arguments")
        };
        assert!(e.message.contains("at most 4194304"), "{}", e.message);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_stored_as_failed_calls_and_imports_nothing() {
        let (dir, conn) = scratch("failed-names");
        let key = BlobKey {
            hash: &[8u8; 20],
            pack: "toy",
            pack_version: 1,
            format_version: FORMAT_VERSION,
        };
        // Refused while it is stored, so its names are not either.
        let mut x = FileExtraction::new();
        let arguments = vec![None; MAX_ARGUMENTS + 1];
        x.calls
            .push(crate::extract::CallSite::new("f", 0, 0).with_arguments(arguments));
        let keys = PackKeys {
            names: CallNames::decode(&5i64.to_le_bytes()).unwrap(),
            imports: links::tests::imports(3),
        };
        let id = insert(&conn, key, Ok(&x), &keys).unwrap();
        let loaded = load(&conn, id, &mut Checked::default()).unwrap().unwrap();
        assert!(matches!(loaded.outcome, StoredOutcome::Failed(_)));
        assert_eq!(loaded.names, CallNames::default());
        let rows: i64 = conn
            .query_row("SELECT count(*) FROM call_names", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 0);
        let imports = links::read(&conn, id, |l| (l.imports.len(), l.not_told)).unwrap();
        assert_eq!(imports, (0, 0));
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn summary_that_disagrees_with_the_rows_is_damage() {
        let (dir, conn) = scratch("summary");
        let hash = [5u8; 20];
        let key = BlobKey {
            hash: &hash,
            pack: "toy",
            pack_version: 1,
            format_version: 1,
        };
        let mut x = FileExtraction::new().with_namespace("acme");
        x.definitions.push(Definition::new(
            "t:A",
            DefinitionKind::Type,
            "class",
            "A",
            0..2,
            "class A",
            Visibility::Public,
        ));
        let id = insert(&conn, key, Ok(&x), &PackKeys::default()).unwrap();
        // Counts changed with a matching summary checksum: only the comparison with the rows
        // can tell.
        for counts in [
            Counts {
                types: 0,
                callables: 1,
                namespace: Some("acme"),
            },
            Counts {
                types: 1,
                callables: 0,
                namespace: None,
            },
        ] {
            conn.execute(
                "UPDATE blobs SET types = ?1, callables = ?2, namespace = ?3, sck = ?4
                 WHERE blob_id = ?5",
                params![
                    counts.types,
                    counts.callables,
                    counts.namespace,
                    summary_checksum(&hash, counts),
                    id
                ],
            )
            .unwrap();
            let loaded = load(&conn, id, &mut Checked::default());
            assert!(
                matches!(&loaded, Err(IndexError::Damaged { message }) if message.contains("summary columns")),
                "{counts:?}: {loaded:?}"
            );
        }
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn type_keys_that_disagree_with_the_definitions_are_damage() {
        let (dir, conn) = scratch("type-keys");
        let hash = [6u8; 20];
        let key = BlobKey {
            hash: &hash,
            pack: "toy",
            pack_version: 1,
            format_version: 1,
        };
        let mut x = FileExtraction::new();
        x.definitions.push(Definition::new(
            "t:A",
            DefinitionKind::Type,
            "class",
            "A",
            0..2,
            "class A",
            Visibility::Public,
        ));
        let id = insert(&conn, key, Ok(&x), &PackKeys::default()).unwrap();
        // A row under checksums that match: only the comparison with the definitions can tell.
        let store = |types: &[u8]| {
            let links = Links {
                types,
                imports: &[],
                packages: &[],
                not_told: 0,
            };
            conn.execute("DELETE FROM links", []).unwrap();
            links::insert(&conn, id, &links).unwrap();
            let row = Row {
                id: b"t:A",
                kind: 0,
                pack_kind: b"class",
                label: b"A",
                parent_ord: None,
                start: 0,
                end: 2,
                signature: b"class A",
                visibility: 0,
                visibility_text: b"",
                body_hash: None,
                supertypes: &encode_supertypes(&[]),
                generated_members: 0,
            };
            let extras = Extras::of(&x).encode();
            let bytes = checksum_bytes(key, 1, &extras, &[], &links, std::iter::once(row));
            let ck = checksum(&hash, &bytes) as i64;
            conn.execute("UPDATE blobs SET ck = ?1", [ck]).unwrap();
            load(&conn, id, &mut Checked::default())
        };
        let right = type_keys(std::iter::once(Declared {
            id: b"t:A",
            label: b"A",
            is_type: true,
            parent: None,
        }));
        assert!(store(&right).unwrap().is_some());
        for wrong in [&[][..], &[0; 12], &right.repeat(2)] {
            let loaded = store(wrong);
            assert!(
                matches!(&loaded, Err(IndexError::Damaged { message }) if message.contains("list of its types")),
                "{loaded:?}"
            );
        }
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_file_with_imports_is_damage() {
        let (dir, conn) = scratch("failed-imports");
        let hash = [4u8; 20];
        let key = BlobKey {
            hash: &hash,
            pack: "toy",
            pack_version: 1,
            format_version: 1,
        };
        let error = PackError::new("boom");
        let id = insert(&conn, key, Err(&error), &PackKeys::default()).unwrap();
        // Under checksums that match, so only the check in question can tell.
        let store = |imports: &[u8], packages: &[u8], not_told: i64| {
            let links = Links {
                types: &[],
                imports,
                packages,
                not_told,
            };
            conn.execute("DELETE FROM links", []).unwrap();
            links::insert(&conn, id, &links).unwrap();
            let extras = Extras::Failed(error.clone()).encode();
            let bytes = checksum_bytes(key, 0, &extras, &[], &links, std::iter::empty());
            let ck = checksum(&hash, &bytes) as i64;
            conn.execute("UPDATE blobs SET ck = ?1", [ck]).unwrap();
            // Refused each time, not only the first time the connection reads it.
            let mut checked = Checked::default();
            let _ = load(&conn, id, &mut checked);
            load(&conn, id, &mut checked)
        };
        assert!(store(&[], &[], 0).unwrap().is_some());
        links::check_all(&conn).unwrap();
        // A sound row for a file that is not stored.
        let extra = Links {
            types: &[],
            imports: &[],
            packages: &[],
            not_told: 0,
        };
        links::insert(&conn, id + 1, &extra).unwrap();
        let found = links::check_all(&conn);
        assert!(
            matches!(&found, Err(IndexError::Damaged { message }) if message.contains("one row for each")),
            "{found:?}"
        );
        for loaded in [
            store(&[1; 8], &[], 0),
            store(&[], &[1; 8], 0),
            store(&[], &[], 1),
        ] {
            assert!(
                matches!(&loaded, Err(IndexError::Damaged { message }) if message.contains("has imports")),
                "{loaded:?}"
            );
        }
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn blob_id_out_of_range_is_damage() {
        let (dir, conn) = scratch("range");
        let hash = [9u8; 20];
        let key = BlobKey {
            hash: &hash,
            pack: "toy",
            pack_version: 1,
            format_version: 1,
        };
        let id = insert(&conn, key, Ok(&FileExtraction::new()), &PackKeys::default()).unwrap();
        // Literal bounds, not the constant, so a wrong constant fails here: the largest key
        // range, `(id << 24) + 2^24`, must fit in an i64.
        for far in [(1_i64 << 39) - 1, 1 << 39, i64::MAX, -1] {
            conn.execute(
                "UPDATE blobs SET blob_id = ?1 WHERE blob_id = ?2",
                params![far, id],
            )
            .unwrap();
            let loaded = load(&conn, far, &mut Checked::default());
            assert!(
                matches!(loaded, Err(IndexError::Damaged { .. })),
                "{far}: {loaded:?}"
            );
            conn.execute(
                "UPDATE blobs SET blob_id = ?1 WHERE blob_id = ?2",
                params![id, far],
            )
            .unwrap();
        }
        assert!(
            load(&conn, MAX_BLOB_ID - 1, &mut Checked::default())
                .unwrap()
                .is_none()
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn format_version_is_part_of_the_key() {
        let (dir, conn) = scratch("format");
        let hash = [7u8; 20];
        let key = BlobKey {
            hash: &hash,
            pack: "toy",
            pack_version: 1,
            format_version: FORMAT_VERSION,
        };
        let id = insert(&conn, key, Ok(&FileExtraction::new()), &PackKeys::default()).unwrap();
        assert_eq!(lookup(&conn, key).unwrap(), Some(id));
        let next = BlobKey {
            format_version: FORMAT_VERSION + 1,
            ..key
        };
        assert_eq!(lookup(&conn, next).unwrap(), None);
        let other = insert(
            &conn,
            next,
            Ok(&FileExtraction::new()),
            &PackKeys::default(),
        )
        .unwrap();
        assert_ne!(other, id);
        // The same key again keeps the first row.
        assert_eq!(
            insert(&conn, key, Ok(&FileExtraction::new()), &PackKeys::default()).unwrap(),
            id
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
