//! The byte encoding of what a blob row holds besides its definitions, and the checksum.
//!
//! Every field is written with its length first, so two different rows never give the same
//! bytes. Reading never trusts a length: each one is checked against the bytes left, so damaged
//! bytes give [`Bad`], never a panic or a large allocation.

use crate::extract::{CallSite, FileExtraction, Import, ImportKind, PackError, Problem, TypeRef};

/// The bytes could not be read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Bad(pub(crate) &'static str);

/// Appends fields to a byte buffer.
#[derive(Debug, Default)]
pub(crate) struct Writer(pub(crate) Vec<u8>);

impl Writer {
    pub(crate) fn u8(&mut self, v: u8) {
        self.0.push(v);
    }

    pub(crate) fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    pub(crate) fn bytes(&mut self, v: &[u8]) {
        // A field over 4 GiB cannot reach here: the reader refuses files over 4 MiB.
        self.u32(u32::try_from(v.len()).unwrap_or(u32::MAX));
        self.0.extend_from_slice(v);
    }

    pub(crate) fn str(&mut self, v: &str) {
        self.bytes(v.as_bytes());
    }

    pub(crate) fn opt_u32(&mut self, v: Option<u32>) {
        match v {
            Some(v) => {
                self.u8(1);
                self.u32(v);
            }
            None => self.u8(0),
        }
    }

    pub(crate) fn opt_bytes(&mut self, v: Option<&[u8]>) {
        match v {
            Some(v) => {
                self.u8(1);
                self.bytes(v);
            }
            None => self.u8(0),
        }
    }

    fn opt_str(&mut self, v: Option<&str>) {
        self.opt_bytes(v.map(str::as_bytes));
    }

    fn type_ref(&mut self, v: &TypeRef) {
        self.str(&v.name);
        self.u8(u8::from(v.resolved));
    }
}

/// Reads fields back from bytes written by [`Writer`].
pub(crate) struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self(bytes)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], Bad> {
        if n > self.0.len() {
            return Err(Bad("a field runs past the end"));
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Ok(head)
    }

    pub(crate) fn u8(&mut self) -> Result<u8, Bad> {
        Ok(self.take(1)?[0])
    }

    pub(crate) fn u32(&mut self) -> Result<u32, Bad> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn flag(&mut self) -> Result<bool, Bad> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Bad("a flag is neither 0 nor 1")),
        }
    }

    fn bytes(&mut self) -> Result<&'a [u8], Bad> {
        let n = self.u32()? as usize;
        self.take(n)
    }

    pub(crate) fn str(&mut self) -> Result<String, Bad> {
        std::str::from_utf8(self.bytes()?)
            .map(str::to_owned)
            .map_err(|_| Bad("text is not UTF-8"))
    }

    fn opt_u32(&mut self) -> Result<Option<u32>, Bad> {
        Ok(if self.flag()? {
            Some(self.u32()?)
        } else {
            None
        })
    }

    fn opt_str(&mut self) -> Result<Option<String>, Bad> {
        Ok(if self.flag()? {
            Some(self.str()?)
        } else {
            None
        })
    }

    pub(crate) fn type_ref(&mut self) -> Result<TypeRef, Bad> {
        let name = self.str()?;
        let resolved = self.flag()?;
        Ok(TypeRef { name, resolved })
    }

    /// A count of items, each at least `min` bytes long, checked against the bytes left so a
    /// damaged count cannot ask for a huge allocation.
    pub(crate) fn count(&mut self, min: usize) -> Result<usize, Bad> {
        let n = self.u32()? as usize;
        if n.saturating_mul(min) > self.0.len() {
            return Err(Bad("a count is larger than the bytes left"));
        }
        Ok(n)
    }

    pub(crate) fn finish(self) -> Result<(), Bad> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(Bad("bytes left over"))
        }
    }
}

/// What a blob row stores besides its definitions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Extras {
    /// The pack returned what the file declares; the definitions are in their own rows.
    Extracted {
        namespace: Option<String>,
        imports: Vec<Import>,
        calls: Vec<CallSite>,
        problems: Vec<Problem>,
    },
    /// The pack failed.
    Failed(PackError),
}

/// The format of [`Extras`] bytes, written first.
/// Format 2 added each call's argument types.
const EXTRAS_FORMAT: u8 = 2;

/// The most call arguments one file may store. An unknown one is a byte in the file and 32 in
/// memory, so without this a crafted row could take 32 times its size; no 4 MiB source file
/// holds as many.
pub(crate) const MAX_ARGUMENTS: usize = 4 << 20;

impl Extras {
    /// Everything but the definitions of `extraction`.
    pub(crate) fn of(extraction: &FileExtraction) -> Self {
        Extras::Extracted {
            namespace: extraction.namespace.clone(),
            imports: extraction.imports.clone(),
            calls: extraction.calls.clone(),
            problems: extraction.problems.clone(),
        }
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.u8(EXTRAS_FORMAT);
        match self {
            Extras::Failed(error) => {
                w.u8(1);
                w.str(&error.message);
                w.opt_u32(error.line);
            }
            Extras::Extracted {
                namespace,
                imports,
                calls,
                problems,
            } => {
                w.u8(0);
                w.opt_str(namespace.as_deref());
                w.u32(len32(imports.len()));
                for i in imports {
                    w.str(&i.target);
                    w.opt_str(i.binds.as_deref());
                    w.u8(match i.kind {
                        ImportKind::Type => 0,
                        ImportKind::StaticMember => 1,
                    });
                    w.u8(u8::from(i.wildcard));
                    w.u32(i.line);
                }
                w.u32(len32(calls.len()));
                for c in calls {
                    w.opt_u32(c.caller);
                    w.str(&c.name);
                    w.opt_str(c.receiver.as_deref());
                    match &c.receiver_type {
                        Some(t) => {
                            w.u8(1);
                            w.type_ref(t);
                        }
                        None => w.u8(0),
                    }
                    w.u32(c.arity);
                    w.u32(len32(c.arguments.len()));
                    for a in &c.arguments {
                        match a {
                            Some(t) => {
                                w.u8(1);
                                w.type_ref(t);
                            }
                            None => w.u8(0),
                        }
                    }
                    w.u32(c.line);
                }
                w.u32(len32(problems.len()));
                for p in problems {
                    w.opt_u32(p.line);
                    w.str(&p.message);
                }
            }
        }
        w.0
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, Bad> {
        let mut r = Reader::new(bytes);
        if r.u8()? != EXTRAS_FORMAT {
            return Err(Bad("unknown extras format"));
        }
        let extras = match r.u8()? {
            1 => {
                let message = r.str()?;
                let line = r.opt_u32()?;
                Extras::Failed(PackError { message, line })
            }
            0 => {
                let namespace = r.opt_str()?;
                // The smallest import is 11 bytes, call 19, argument 1, problem 5 (empty
                // text, no options).
                let mut imports = Vec::new();
                for _ in 0..r.count(11)? {
                    let target = r.str()?;
                    let binds = r.opt_str()?;
                    let kind = match r.u8()? {
                        0 => ImportKind::Type,
                        1 => ImportKind::StaticMember,
                        _ => return Err(Bad("unknown import kind")),
                    };
                    let wildcard = r.flag()?;
                    let line = r.u32()?;
                    imports.push(Import {
                        target,
                        binds,
                        kind,
                        wildcard,
                        line,
                    });
                }
                let mut calls = Vec::new();
                let mut arguments_left = MAX_ARGUMENTS;
                for _ in 0..r.count(19)? {
                    let caller = r.opt_u32()?;
                    let name = r.str()?;
                    let receiver = r.opt_str()?;
                    let receiver_type = if r.flag()? { Some(r.type_ref()?) } else { None };
                    let arity = r.u32()?;
                    let count = r.count(1)?;
                    arguments_left = arguments_left
                        .checked_sub(count)
                        .ok_or(Bad("too many call arguments"))?;
                    let mut arguments = Vec::new();
                    for _ in 0..count {
                        arguments.push(if r.flag()? { Some(r.type_ref()?) } else { None });
                    }
                    let line = r.u32()?;
                    calls.push(CallSite {
                        caller,
                        name,
                        receiver,
                        receiver_type,
                        arity,
                        arguments,
                        line,
                    });
                }
                let mut problems = Vec::new();
                for _ in 0..r.count(5)? {
                    let line = r.opt_u32()?;
                    let message = r.str()?;
                    problems.push(Problem { line, message });
                }
                Extras::Extracted {
                    namespace,
                    imports,
                    calls,
                    problems,
                }
            }
            _ => return Err(Bad("unknown outcome")),
        };
        r.finish()?;
        Ok(extras)
    }
}

/// The supertypes column.
pub(crate) fn encode_supertypes(supertypes: &[TypeRef]) -> Vec<u8> {
    let mut w = Writer::default();
    w.u32(len32(supertypes.len()));
    for t in supertypes {
        w.type_ref(t);
    }
    w.0
}

pub(crate) fn decode_supertypes(bytes: &[u8]) -> Result<Vec<TypeRef>, Bad> {
    let mut r = Reader::new(bytes);
    let mut out = Vec::new();
    // The smallest type reference is 5 bytes.
    for _ in 0..r.count(5)? {
        out.push(r.type_ref()?);
    }
    r.finish()?;
    Ok(out)
}

fn len32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// The checksum of one blob: xxh3-64 over `bytes`, seeded from the first 8 bytes of the blob's
/// hash (little-endian).
pub(crate) fn checksum(hash: &[u8], bytes: &[u8]) -> u64 {
    let mut seed = [0u8; 8];
    for (s, h) in seed.iter_mut().zip(hash) {
        *s = *h;
    }
    xxhash_rust::xxh3::xxh3_64_with_seed(bytes, u64::from_le_bytes(seed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full() -> Extras {
        Extras::Extracted {
            namespace: Some("com.acme".into()),
            imports: vec![
                Import::new("java.util.List", ImportKind::Type, 2),
                Import::new("x.Y.z", ImportKind::StaticMember, 3)
                    .with_binds("z2")
                    .wildcard(),
            ],
            calls: vec![
                CallSite::new("save", 2, 7)
                    .with_caller(1)
                    .with_receiver("repo")
                    .with_receiver_type(TypeRef::resolved("com.acme.Repo")),
                CallSite::new("helper", 2, 8)
                    .with_receiver_type(TypeRef::unresolved("Thing"))
                    .with_arguments(vec![Some(TypeRef::unresolved("int")), None]),
            ],
            problems: vec![Problem::new("half").at_line(9), Problem::new("whole")],
        }
    }

    #[test]
    fn extras_round_trip() {
        for extras in [
            full(),
            Extras::Failed(PackError::new("boom").at_line(4)),
            Extras::Failed(PackError::new("")),
            Extras::of(&FileExtraction::new()),
        ] {
            assert_eq!(Extras::decode(&extras.encode()), Ok(extras));
        }
        let supers = vec![TypeRef::resolved("a.B"), TypeRef::unresolved("C")];
        assert_eq!(decode_supertypes(&encode_supertypes(&supers)), Ok(supers));
    }

    #[test]
    fn smallest_items_round_trip() {
        // Each count is checked against the bytes left using the smallest item size, so a run
        // of the smallest items must still read back.
        for n in [1, 5, 8, 40] {
            let extras = Extras::Extracted {
                namespace: None,
                imports: (0..n)
                    .map(|_| Import::new("", ImportKind::Type, 0))
                    .collect(),
                calls: Vec::new(),
                problems: Vec::new(),
            };
            assert_eq!(Extras::decode(&extras.encode()), Ok(extras), "{n} imports");
            let extras = Extras::Extracted {
                namespace: None,
                imports: Vec::new(),
                calls: (0..n).map(|_| CallSite::new("", 0, 0)).collect(),
                problems: Vec::new(),
            };
            assert_eq!(Extras::decode(&extras.encode()), Ok(extras), "{n} calls");
            let extras = Extras::Extracted {
                namespace: None,
                imports: Vec::new(),
                calls: vec![CallSite::new("", 0, 0).with_arguments(vec![None; n])],
                problems: Vec::new(),
            };
            assert_eq!(
                Extras::decode(&extras.encode()),
                Ok(extras),
                "{n} arguments"
            );
            let extras = Extras::Extracted {
                namespace: None,
                imports: Vec::new(),
                calls: Vec::new(),
                problems: (0..n).map(|_| Problem::new("")).collect(),
            };
            assert_eq!(Extras::decode(&extras.encode()), Ok(extras), "{n} problems");
        }
        let supers = vec![TypeRef::unresolved(""); 8];
        assert_eq!(decode_supertypes(&encode_supertypes(&supers)), Ok(supers));
    }

    #[test]
    fn damaged_bytes_are_refused_never_panic() {
        let bytes = full().encode();
        // Every truncation, and every single-byte change, either fails or decodes to something.
        for n in 0..bytes.len() {
            assert!(Extras::decode(&bytes[..n]).is_err(), "truncated to {n}");
        }
        for i in 0..bytes.len() {
            for v in [0u8, 1, 0x7f, 0xff] {
                let mut damaged = bytes.clone();
                damaged[i] = v;
                let _ = Extras::decode(&damaged);
            }
        }
        // A count far larger than the bytes left is refused before allocating.
        let mut w = Writer::default();
        w.u32(u32::MAX);
        assert!(decode_supertypes(&w.0).is_err());
    }

    #[test]
    fn checksum_pins_a_vector() {
        let hash: Vec<u8> = (1..=20).collect();
        // A regression pin, from xxhash-rust 0.8.21 (whose unseeded output `BodyHash`'s test
        // checks against the reference): the seed is 0x0807060504030201. A change to the seed,
        // the hash or the encoding changes every stored checksum and needs a new schema version.
        assert_eq!(
            format!("{:016x}", checksum(&hash, &full().encode())),
            "d10dc31785ddd445"
        );
        assert_ne!(checksum(&hash, b"a"), checksum(&[0; 20], b"a"));
    }
}
