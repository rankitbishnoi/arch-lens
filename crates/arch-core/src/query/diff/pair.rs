//! Which definitions that only one side has are one definition under another id.
//!
//! A removed and an added definition are one when they share a body hash, something links the
//! two places, and neither has another candidate. An empty method, an interface and a class with
//! no fields all share a hash, and so do the getters of unrelated classes, so a hash alone never
//! pairs; a missed rename shows as removed and added, which is true, and a wrong pair is not.
//!
//! Types come first, since what is under a renamed type is known by its place there, also when
//! its own body changed. Then the callables that are left. Each lookup is by hash map, so many
//! definitions with one body cost a lookup each.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Write as _;

use crate::extract::BodyHash;

use super::super::NodeKind;
use super::nodes::{At, ComparedFile, Lone, Renamed, Settled};
use super::{BASE, COMPARE, ChangedField, RenameLink, other};

/// The most definitions with one body, in places linked in one way, that are held against each
/// other. With more, none of them is paired.
const MAX_ALIKE: usize = 16;

/// The same for types with one set of members. Many classes may implement one interface, and most
/// of them are told apart by their names; they are all of one size, so comparing two is cheap.
const MAX_SAME_MEMBERS: usize = 256;

/// How many renamed definitions around one are looked at for a name in its id. An id that names one
/// further out reads as another id, so what has it is not taken for the same place.
const MAX_AROUND: usize = 16;

/// What is known of a definition only one side has.
#[derive(Debug, Clone, Copy)]
enum State {
    /// It has the same id at another path, by its position in [`Settled::moved`].
    Moved(usize),
    /// It has another id, by its position in [`Pairing::pairs`].
    Renamed(usize),
    /// Not settled. `usable` when it may be paired, `held` when the other list has its id
    /// elsewhere. One that may not be paired still counts as a candidate: the other one may be it.
    Left { usable: bool, held: bool },
}

/// The definition around another one.
#[derive(Debug, Clone, Copy)]
enum Parent {
    None,
    /// Both sides have it, in this file.
    Both,
    Lone(At),
}

/// Where a definition is, in one of the ways that can link it to one on the other side: two are
/// linked when they share one of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Place {
    File(usize),
    /// Under a definition that moved, or that was renamed, by the pair's position.
    Moved(usize),
    Renamed(usize),
    /// Under something that both sides have. This links only two of one name, or two types whose
    /// members say so.
    Stays,
}

/// What two definitions must share besides their place and their body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Share<'f> {
    Nothing,
    Label(&'f str),
    /// The same members but for the type's own name, by [`Members::set`].
    Members(usize),
}

impl Share<'_> {
    /// The most definitions that may share a key.
    fn most(&self) -> usize {
        match self {
            Share::Members(_) => MAX_SAME_MEMBERS,
            Share::Nothing | Share::Label(_) => MAX_ALIKE,
        }
    }
}

type Key<'f> = (Place, BodyHash, Share<'f>);

/// What a member is but for its name: its body, or its signature when it has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Content {
    Body(BodyHash),
    Signature(usize),
}

/// What is directly under a type, with the type's own name taken out.
#[derive(Debug)]
struct Members {
    /// Sorted: which member, and what it is.
    all: Vec<(usize, Content)>,
    /// The number of this set of members, whatever they contain. Two types share it only when
    /// they have the same ones.
    set: usize,
    /// The number of the type's signature with its own name set aside.
    signature: usize,
}

/// One pair of ids, compare's definition and base's.
#[derive(Debug)]
struct Pair {
    ats: [At; 2],
    link: RenameLink,
    /// The pair of the definitions around it, when they were renamed too.
    up: Option<usize>,
}

struct Pairing<'f> {
    files: &'f [ComparedFile],
    /// By side, file, and position among the file's lone definitions.
    state: [Vec<Vec<State>>; 2],
    /// By side, the lone definitions directly under a lone one.
    children: [HashMap<At, Vec<At>>; 2],
    pairs: Vec<Pair>,
}

/// Pairs what was renamed, and takes it out of `settled.lookups`, whose `held` must be known.
pub(super) fn pair_renamed(files: &[ComparedFile], settled: &mut Settled) {
    if settled.lookups.iter().any(Vec::is_empty) {
        return;
    }
    let mut p = Pairing::new(files, settled);
    p.pair_types();
    let callables = p.left(NodeKind::Callable);
    p.pair_among(
        &callables,
        |p, side, at| p.callable_keys(side, at),
        // A constructor is not a method, though `this.x = x` is the body of both.
        |p, c, b| p.lone(COMPARE, c).kept.pack_kind == p.lone(BASE, b).kept.pack_kind,
        |_, _| true,
    );
    for (there, lookups) in settled.lookups.iter_mut().enumerate() {
        lookups.retain(|l| matches!(p.state_of(other(there), l.at), State::Left { .. }));
    }
    settled.renamed = p
        .pairs
        .iter()
        .map(|pair| Renamed {
            ats: pair.ats,
            fields: p.fields(pair),
            link: pair.link,
        })
        .collect();
}

impl<'f> Pairing<'f> {
    fn new(files: &'f [ComparedFile], settled: &Settled) -> Self {
        let mut state = [COMPARE, BASE].map(|side| -> Vec<Vec<State>> {
            let unknown = State::Left {
                usable: false,
                held: false,
            };
            files
                .iter()
                .map(|f| vec![unknown; f.lone[side].len()])
                .collect()
        });
        for (n, (ats, _)) in settled.moved.iter().enumerate() {
            for side in [COMPARE, BASE] {
                let (f, i) = ats[side];
                state[side][f][i] = State::Moved(n);
            }
        }
        for (there, lookups) in settled.lookups.iter().enumerate() {
            let side = other(there);
            for lookup in lookups {
                let (f, i) = lookup.at;
                state[side][f][i] = State::Left {
                    // A problem in its own file may have given it its id or its body.
                    usable: lookup.reason.is_none() && !lookup.held && !files[f].flagged(side),
                    held: lookup.held,
                };
            }
        }
        let mut out = Pairing {
            files,
            state,
            children: [HashMap::new(), HashMap::new()],
            pairs: Vec::new(),
        };
        for side in [COMPARE, BASE] {
            for (f, file) in files.iter().enumerate() {
                for i in 0..file.lone[side].len() {
                    if let Parent::Lone(up) = out.parent(side, (f, i)) {
                        out.children[side].entry(up).or_default().push((f, i));
                    }
                }
            }
        }
        out
    }

    fn lone(&self, side: usize, (f, i): At) -> &'f Lone {
        &self.files[f].lone[side][i]
    }

    fn state_of(&self, side: usize, (f, i): At) -> State {
        self.state[side][f][i]
    }

    fn parent(&self, side: usize, at: At) -> Parent {
        let Some(ord) = self.lone(side, at).parent else {
            return Parent::None;
        };
        match self.files[at.0].lone[side].binary_search_by_key(&ord, |l| l.ord) {
            Ok(i) => Parent::Lone((at.0, i)),
            Err(_) => Parent::Both,
        }
    }

    /// The definitions of one kind that are not settled, by side.
    fn left(&self, kind: NodeKind) -> [Vec<At>; 2] {
        [COMPARE, BASE].map(|side| {
            let files = self.files.iter().enumerate();
            files
                .flat_map(|(f, file)| (0..file.lone[side].len()).map(move |i| (f, i)))
                .filter(|&at| {
                    self.lone(side, at).kept.kind == kind
                        && matches!(self.state_of(side, at), State::Left { .. })
                })
                .collect()
        })
    }

    /// Every way in which a definition can be linked to one on the other side.
    fn places(&self, side: usize, at: At) -> impl Iterator<Item = Place> {
        let (under, stays) = match self.parent(side, at) {
            // Its file stands for what is around a callable that is in no definition. A type
            // that is in none has to share members instead.
            Parent::None => (
                None,
                self.lone(side, at).kept.kind == NodeKind::Type
                    || self.files[at.0].exists == [true, true],
            ),
            Parent::Both => (None, true),
            Parent::Lone(up) => match self.state_of(side, up) {
                State::Moved(n) => (Some(Place::Moved(n)), true),
                State::Renamed(n) => (Some(Place::Renamed(n)), false),
                State::Left { held, .. } => (None, held),
            },
        };
        [
            Some(Place::File(at.0)),
            under,
            stays.then_some(Place::Stays),
        ]
        .into_iter()
        .flatten()
    }

    fn callable_keys(&self, side: usize, at: At) -> Vec<Key<'f>> {
        let lone = self.lone(side, at);
        let Some(body) = lone.body else {
            return Vec::new();
        };
        self.places(side, at)
            .map(|place| {
                let share = match place {
                    Place::Stays => Share::Label(&lone.kept.label),
                    _ => Share::Nothing,
                };
                (place, body, share)
            })
            .collect()
    }

    /// Pairs those of `left` that are each other's only candidate: they share a key, and `alike`
    /// says that they may be one. `take` can leave a pair for later.
    fn pair_among(
        &mut self,
        left: &[Vec<At>; 2],
        keys: impl Fn(&Self, usize, At) -> Vec<Key<'f>>,
        alike: impl Fn(&Self, At, At) -> bool,
        take: impl Fn(&Self, [At; 2]) -> bool,
    ) -> Vec<usize> {
        let by_key = [COMPARE, BASE].map(|side| {
            let mut by_key: HashMap<Key<'f>, Vec<At>> = HashMap::new();
            for &at in &left[side] {
                for key in keys(self, side, at) {
                    let same = by_key.entry(key).or_default();
                    // One too many says that there are too many.
                    if same.len() <= key.2.most() {
                        same.push(at);
                    }
                }
            }
            by_key
        });
        let only = |side: usize, at: At| -> Option<At> {
            let mut found = None;
            for key in keys(self, side, at) {
                let [mine, same] = [side, other(side)]
                    .map(|side| by_key[side].get(&key).map_or(&[][..], Vec::as_slice));
                // With too many on this side, none on the other has a single candidate. Asking
                // here keeps many small types from each being held against one large one.
                let most = key.2.most();
                if same.len() > most || (!same.is_empty() && mine.len() > most) {
                    return None;
                }
                for &candidate in same {
                    let [c, b] = if side == COMPARE {
                        [at, candidate]
                    } else {
                        [candidate, at]
                    };
                    if found == Some(candidate) || !alike(self, c, b) {
                        continue;
                    }
                    if found.is_some() {
                        return None;
                    }
                    found = Some(candidate);
                }
            }
            found
        };
        let mut pairs = Vec::new();
        for &b in &left[BASE] {
            if let Some(c) = only(BASE, b)
                && only(COMPARE, c) == Some(b)
                && self.may_pair([c, b])
                && take(self, [c, b])
            {
                pairs.push([c, b]);
            }
        }
        pairs
            .into_iter()
            .map(|ats| {
                let link = self.link(ats);
                self.add(ats, link)
            })
            .collect()
    }

    /// Whether both can be trusted, and one pack version stored them.
    fn may_pair(&self, [c, b]: [At; 2]) -> bool {
        let usable = |side, at| matches!(self.state_of(side, at), State::Left { usable: true, .. });
        usable(COMPARE, c)
            && usable(BASE, b)
            && self.files[c.0].stamps[COMPARE] == self.files[b.0].stamps[BASE]
    }

    /// The renamed pair that is around both, if one is.
    fn renamed_around(&self, [c, b]: [At; 2]) -> Option<usize> {
        match (self.parent(COMPARE, c), self.parent(BASE, b)) {
            (Parent::Lone(c), Parent::Lone(b)) => {
                match (self.state_of(COMPARE, c), self.state_of(BASE, b)) {
                    (State::Renamed(c), State::Renamed(b)) if c == b => Some(c),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn link(&self, ats: [At; 2]) -> RenameLink {
        let [c, b] = ats;
        let same_parent = match (self.parent(COMPARE, c), self.parent(BASE, b)) {
            (Parent::Both, Parent::Both) => {
                c.0 == b.0 && self.id_around(COMPARE, c) == self.id_around(BASE, b)
            }
            (Parent::Lone(c), Parent::Lone(b)) => {
                match (self.state_of(COMPARE, c), self.state_of(BASE, b)) {
                    (State::Moved(c), State::Moved(b)) => c == b,
                    (State::Renamed(c), State::Renamed(b)) => c == b,
                    _ => false,
                }
            }
            _ => false,
        };
        if same_parent {
            RenameLink::Parent
        } else if c.0 == b.0 {
            RenameLink::File
        } else if self.children[COMPARE].contains_key(&c)
            && self.lone(COMPARE, c).kept.kind == NodeKind::Type
        {
            RenameLink::Members
        } else {
            RenameLink::Name
        }
    }

    fn id_around(&self, side: usize, at: At) -> Option<&'f str> {
        let up = self.lone(side, at).kept.up?;
        Some(&self.files[at.0].enclosing[side][up as usize].id)
    }

    fn add(&mut self, ats: [At; 2], link: RenameLink) -> usize {
        let n = self.pairs.len();
        let up = self.renamed_around(ats);
        self.pairs.push(Pair { ats, link, up });
        for side in [COMPARE, BASE] {
            let (f, i) = ats[side];
            self.state[side][f][i] = State::Renamed(n);
        }
        n
    }

    // ------------------------------------------------------------------ types

    /// Types, the outermost first: what is under one that was renamed goes with it, before it
    /// could be taken for something else.
    fn pair_types(&mut self) {
        let left = self.left(NodeKind::Type);
        let members = self.members(&left);
        // Those that are the same but for where they are first: classes that implement one
        // interface may differ in little else, and when several move together their names tell
        // them apart. One name with other members, or another signature, is a candidate like any
        // other.
        for (outermost, by_name) in [(true, true), (true, false), (false, true), (false, false)] {
            let left = self.left(NodeKind::Type);
            let new = self.pair_among(
                &left,
                |p, side, at| p.type_keys(side, at, &members[side][&at], by_name),
                |p, c, b| p.types_alike(c, b, &members[COMPARE][&c], &members[BASE][&b]),
                |p, [c, b]| {
                    let (new, old) = (&members[COMPARE][&c], &members[BASE][&b]);
                    (!by_name || (new.all == old.all && new.signature == old.signature))
                        && (!outermost || !(p.is_in_left(COMPARE, c) || p.is_in_left(BASE, b)))
                },
            );
            self.follow(new);
        }
    }

    /// Whether the definition around this one is gone from the other list, and not settled yet.
    fn is_in_left(&self, side: usize, at: At) -> bool {
        match self.parent(side, at) {
            Parent::Lone(up) => {
                matches!(self.state_of(side, up), State::Left { held: false, .. })
            }
            Parent::None | Parent::Both => false,
        }
    }

    /// The keys of a type: with `by_name`, only those that need another type of its name.
    fn type_keys(&self, side: usize, at: At, members: &Members, by_name: bool) -> Vec<Key<'f>> {
        let lone = self.lone(side, at);
        let Some(body) = lone.body else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for place in self.places(side, at) {
            out.push((place, body, Share::Label(&lone.kept.label)));
            if !by_name && !members.all.is_empty() {
                out.push((place, body, Share::Members(members.set)));
            }
        }
        out
    }

    /// Whether two types with one body hash may be one type. The hash says nothing of a type
    /// with no fields, so their members have to.
    fn types_alike(&self, c: At, b: At, new: &Members, old: &Members) -> bool {
        let (c, b) = (self.lone(COMPARE, c), self.lone(BASE, b));
        let same = shared(&new.all, &old.all);
        if c.kept.label != b.kept.label {
            // Two names share a key only when they have the same members. More than half of those
            // must be the same: classes that implement one interface have the same members too, and
            // perhaps the same constructor. So must the signature: two exceptions, or two
            // repositories, are often one trivial member each, and differ in what they extend.
            return same * 2 > new.all.len() && new.signature == old.signature;
        }
        if new.all.is_empty() && old.all.is_empty() {
            c.signature == b.signature
        } else {
            same > 0
        }
    }

    /// What is directly under each of `types`, by side.
    fn members(&self, types: &[Vec<At>; 2]) -> [HashMap<At, Members>; 2] {
        let mut texts: HashMap<(NodeKind, Cow<'f, str>), usize> = HashMap::new();
        let mut sets: HashMap<Vec<usize>, usize> = HashMap::new();
        [COMPARE, BASE].map(|side| {
            let of = |at: &At| {
                let of = &self.lone(side, *at).kept;
                let own = |word: &str| (word == of.label).then_some(0);
                let mut number = |kind, text| {
                    let next = texts.len();
                    *texts.entry((kind, text)).or_insert(next)
                };
                let mut all = Vec::new();
                for &child in self.children[side].get(at).into_iter().flatten() {
                    let child = self.lone(side, child);
                    let id = without(&child.kept.id, &of.id);
                    let which = number(child.kept.kind, renamed_words(id, own));
                    let content = match child.body {
                        Some(body) => Content::Body(body),
                        None => {
                            let signature = renamed_words(&child.signature, own);
                            Content::Signature(number(child.kept.kind, signature))
                        }
                    };
                    all.push((which, content));
                }
                all.sort_unstable();
                let next = sets.len();
                let set = all.iter().map(|&(which, _)| which).collect();
                let set = *sets.entry(set).or_insert(next);
                let signature = renamed_words(&self.lone(side, *at).signature, own);
                let signature = number(of.kind, signature);
                (
                    *at,
                    Members {
                        all,
                        set,
                        signature,
                    },
                )
            };
            types[side].iter().map(of).collect()
        })
    }

    /// Pairs what is under each of `pairs`, at any depth, by its place there: the same kind and
    /// the same id under the type but for the types' own names. The type says that they are
    /// one, so their bodies may differ.
    fn follow(&mut self, mut pairs: Vec<usize>) {
        while let Some(n) = pairs.pop() {
            let ats = self.pairs[n].ats;
            let [new, old] = [COMPARE, BASE].map(|side| {
                let of = &self.lone(side, ats[side]).kept.id;
                let mut by_place: HashMap<(NodeKind, Cow<'f, str>), (usize, At)> = HashMap::new();
                for &at in self.children[side].get(&ats[side]).into_iter().flatten() {
                    let child = &self.lone(side, at).kept;
                    let text = without(&child.id, of);
                    let text = renamed_words(text, |word| self.name_around(side, Some(n), word));
                    by_place.entry((child.kind, text)).or_insert((0, at)).0 += 1;
                }
                by_place
            });
            let mut found: Vec<[At; 2]> = old
                .iter()
                .filter_map(|(place, &(count, b))| match new.get(place) {
                    Some(&(1, c)) if count == 1 && self.may_pair([c, b]) => Some([c, b]),
                    _ => None,
                })
                .collect();
            found.sort_unstable();
            for ats in found {
                let child = self.add(ats, RenameLink::Parent);
                if self.children[BASE].contains_key(&ats[BASE]) {
                    pairs.push(child);
                }
            }
        }
    }

    // ------------------------------------------------------------------ names

    /// How far out the renamed definition called `word` on `side` is, from pair `at` on.
    fn name_around(&self, side: usize, at: Option<usize>, word: &str) -> Option<usize> {
        let around = std::iter::successors(at, |&n| self.pairs[n].up);
        let mut labels = around
            .take(MAX_AROUND)
            .map(|n| &self.lone(side, self.pairs[n].ats[side]).kept.label);
        labels
            .position(|label| {
                #[cfg(test)]
                super::tests::count_name();
                label == word
            })
            .map(|i| i + 1)
    }

    /// What differs between the two of a pair besides the name. A signature is text that core
    /// cannot read: `@RolesAllowed("Admin") class Admin` has the name in it twice, and only one is
    /// the class's own. So the name is set aside only where it is there once, and the names of
    /// what is around it never.
    fn fields(&self, pair: &Pair) -> Vec<ChangedField> {
        let lone = [COMPARE, BASE].map(|side| self.lone(side, pair.ats[side]));
        // An id also says what a pack made of the parameter types: with another import, `ok(Token)`
        // reads the same and takes something else.
        let places = [COMPARE, BASE].map(|side| {
            let up = self.id_around(side, pair.ats[side]);
            match (lone[side].kept.kind, up) {
                (NodeKind::Callable, Some(up)) => without(&lone[side].kept.id, up),
                _ => "",
            }
        });
        let labels = lone.map(|l| l.kept.label.as_str());
        let signatures = lone.map(|l| l.signature.as_str());
        let mut fields = Vec::new();
        if differ(signatures, labels) || differ(places, labels) {
            fields.push(ChangedField::Signature);
        }
        if lone[COMPARE].body != lone[BASE].body {
            fields.push(ChangedField::Body);
        }
        fields
    }
}

/// `id` without the id of what is around it, when it starts with it.
fn without<'t>(id: &'t str, around: &str) -> &'t str {
    id.strip_prefix(around).unwrap_or(id)
}

/// How many entries two sorted lists have in common.
fn shared<T: Ord>(a: &[T], b: &[T]) -> usize {
    let (mut i, mut j, mut same) = (0, 0, 0);
    while let (Some(x), Some(y)) = (a.get(i), b.get(j)) {
        match x.cmp(y) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => (i, j, same) = (i + 1, j + 1, same + 1),
        }
    }
    same
}

/// Whether two texts differ in more than the name each has in it once.
fn differ(texts: [&str; 2], names: [&str; 2]) -> bool {
    let count = |side: usize| {
        let words = texts[side].split(|c| !in_word(c));
        words.filter(|&word| word == names[side]).count()
    };
    let once = count(COMPARE) == 1 && count(BASE) == 1;
    let [c, b] = [COMPARE, BASE].map(|side| {
        renamed_words(texts[side], |word| {
            (once && word == names[side]).then_some(0)
        })
    });
    c != b
}

/// Whether `c` is part of a word: a letter, a digit or `_`. Not `$`, which nests one name in
/// another in ids, so a name with a `$` in it is never found and reads as changed.
fn in_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `text` with each word that `name` knows replaced by the number it gives, so that two texts
/// that differ only in those names read the same.
fn renamed_words(text: &str, name: impl Fn(&str) -> Option<usize>) -> Cow<'_, str> {
    #[cfg(test)]
    super::tests::count_text(text);
    let mut out = String::new();
    let mut copied = 0;
    let mut at = 0;
    while let Some(start) = text[at..].find(in_word).map(|i| at + i) {
        let end = text[start..]
            .find(|c| !in_word(c))
            .map_or(text.len(), |i| start + i);
        if let Some(n) = name(&text[start..end]) {
            out.push_str(&text[copied..start]);
            // A NUL sets it apart from any word. A pack that lets one through into an id or a
            // signature can at worst make two of its own texts read the same here.
            let _ = write!(out, "\0{n}\0");
            copied = end;
        }
        at = end;
    }
    if copied == 0 {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[copied..]);
    // These are kept until every pair is made.
    out.shrink_to_fit();
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_replaced_as_whole_words() {
        let foo = |word: &str| (word == "Foo").then_some(0);
        let of = |text: &str| renamed_words(text, foo).into_owned();
        assert_eq!(of("#m(Foo,Food,Foo[])"), "#m(\u{0}0\0,Food,\u{0}0\0[])");
        assert_eq!(of("Foo"), "\u{0}0\0");
        assert_eq!(of("$Foo_1.aFoo é"), "$Foo_1.aFoo é");
        assert_eq!(of(""), "");
    }

    #[test]
    fn shared_counts_each_entry_once() {
        assert_eq!(shared(&[1, 2, 2, 4], &[2, 2, 2, 3, 4]), 3);
        assert_eq!(shared::<u8>(&[], &[1]), 0);
    }
}
