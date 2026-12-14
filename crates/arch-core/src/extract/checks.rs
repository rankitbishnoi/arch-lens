//! The checks core applies to every pack result: canonical order, then the definition rules.

use std::cmp::Reverse;
use std::collections::HashMap;

use super::{Definition, FileExtraction, Problem};

/// Puts the definitions in canonical order and drops the ones that break the rules, each with a
/// [`Problem`]. Call sites keep naming the same definitions. See the module docs.
pub(crate) fn settle(mut extraction: FileExtraction) -> FileExtraction {
    let written = std::mem::take(&mut extraction.definitions);
    let count = written.len();

    // Canonical order: first line, then the widest range first (so an enclosing definition
    // comes before what it encloses), then the shallowest nesting (so a parent comes before a
    // child on exactly the same lines), then the id.
    let depth = nesting_depths(&written);
    let mut order: Vec<usize> = (0..count).collect();
    order.sort_by(|&a, &b| {
        let (da, db) = (depth[a], depth[b]);
        let (a, b) = (&written[a], &written[b]);
        a.lines
            .start
            .cmp(&b.lines.start)
            .then(b.lines.end.cmp(&a.lines.end))
            .then(da.cmp(&db))
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut slots: Vec<Option<Definition>> = written.into_iter().map(Some).collect();
    let mut kept: Vec<Definition> = Vec::with_capacity(count);
    // For each index as the pack wrote it, its index in `kept`, if kept.
    let mut new_index: Vec<Option<u32>> = vec![None; count];
    let mut index_of: HashMap<String, usize> = HashMap::with_capacity(count);
    let mut problems = Vec::new();

    for written_index in order {
        let Some(def) = slots[written_index].take() else {
            continue;
        };
        let line = def.lines.start;
        let reject = if def.id.is_empty() {
            Some("a definition has an empty id; left out".to_owned())
        } else if def.lines.start > def.lines.end {
            Some(format!(
                "definition {:?} ends (line {}) before it starts; left out",
                def.id,
                u64::from(def.lines.end) + 1
            ))
        } else if index_of.contains_key(&def.id) {
            Some(format!(
                "definition {:?} is declared more than once; only the first is kept",
                def.id
            ))
        } else if let Some(parent) = &def.parent {
            match index_of.get(parent) {
                None => Some(format!(
                    "definition {:?} names {parent:?} as its parent, which is not a definition before it in this file; left out",
                    def.id
                )),
                Some(&p) => {
                    let enclosing = &kept[p].lines;
                    (enclosing.start > def.lines.start || def.lines.end > enclosing.end).then(
                        || {
                            format!(
                                "definition {:?} lies outside its parent {parent:?}; left out",
                                def.id
                            )
                        },
                    )
                }
            }
        } else {
            None
        };
        let placed = match (reject, u32::try_from(kept.len())) {
            (Some(message), _) => Err(message),
            (None, Err(_)) => Err(format!(
                "definition {:?} is past the {}th definition of the file; left out",
                def.id,
                u32::MAX
            )),
            (None, Ok(at)) => Ok(at),
        };
        match placed {
            Err(message) => problems.push(Problem::new(message).at_line(line)),
            Ok(at) => {
                new_index[written_index] = Some(at);
                index_of.insert(def.id.clone(), kept.len());
                kept.push(def);
            }
        }
    }

    for call in &mut extraction.calls {
        if let Some(caller) = call.caller {
            call.caller = match new_index.get(caller as usize) {
                Some(&moved) => moved,
                None => {
                    problems.push(
                        Problem::new(format!(
                            "call to {:?} names definition {caller}, but the file has {count}",
                            call.name
                        ))
                        .at_line(call.line),
                    );
                    None
                }
            };
        }
    }

    extraction.definitions = kept;
    extraction.problems.extend(problems);
    extraction
}

/// How deeply each definition is nested through its `parent` links (0 at the top level, or when
/// the parent is not among the definitions). Linear in the number of definitions: each parent is
/// resolved once and each depth is worked out once. A cycle stops the climb; the parent check
/// drops its members anyway.
fn nesting_depths(written: &[Definition]) -> Vec<usize> {
    const UNSET: usize = usize::MAX;
    let count = written.len();
    // Where an id repeats, follow the copy canonical order keeps: the earliest start, then the
    // widest range, then the first written.
    let mut holder: HashMap<&str, usize> = HashMap::with_capacity(count);
    for (i, def) in written.iter().enumerate() {
        holder
            .entry(def.id.as_str())
            .and_modify(|held| {
                let kept = &written[*held].lines;
                if (def.lines.start, Reverse(def.lines.end)) < (kept.start, Reverse(kept.end)) {
                    *held = i;
                }
            })
            .or_insert(i);
    }
    let parent: Vec<Option<usize>> = written
        .iter()
        .map(|d| d.parent.as_deref().and_then(|p| holder.get(p).copied()))
        .collect();

    let mut depth = vec![UNSET; count];
    let mut path = Vec::new();
    for start in 0..count {
        let mut at = start;
        let mut base = 0;
        while depth[at] == UNSET {
            // Provisional, so a cycle that leads back here ends the climb.
            depth[at] = 0;
            path.push(at);
            match parent[at] {
                Some(p) if depth[p] != UNSET => {
                    base = depth[p] + 1;
                    break;
                }
                Some(p) => at = p,
                None => break,
            }
        }
        for (i, node) in path.drain(..).rev().enumerate() {
            depth[node] = base + i;
        }
    }
    depth
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::{DefinitionKind, Visibility};

    fn def(id: &str, lines: std::ops::Range<u32>) -> Definition {
        Definition::new(
            id,
            DefinitionKind::Type,
            "type",
            "T",
            lines,
            "T",
            Visibility::Public,
        )
    }

    #[test]
    fn problem_text_escapes_what_the_file_wrote() {
        let mut x = FileExtraction::new();
        x.definitions.push(def("a\nforged line", 0..1));
        x.definitions.push(def("a\nforged line", 0..1));
        let x = settle(x);
        assert_eq!(x.definitions.len(), 1);
        assert_eq!(x.problems.len(), 1);
        assert!(
            x.problems[0].message.contains(r#""a\nforged line""#),
            "{}",
            x.problems[0].message
        );
        assert!(!x.problems[0].message.contains('\n'));
    }

    #[test]
    fn every_problem_message_escapes_what_the_file_wrote() {
        let mut x = FileExtraction::new();
        x.definitions.push(def("outer", 0..2));
        // Built field by field: a reversed range is the point of this case.
        let reversed = std::ops::Range { start: 5, end: 3 };
        x.definitions.push(def("reversed\n", reversed));
        x.definitions
            .push(def("orphan\n", 6..7).with_parent("missing\n"));
        x.definitions
            .push(def("outside\n", 1..9).with_parent("outer"));
        x.calls
            .push(crate::extract::CallSite::new("call\n", 0, 8).with_caller(42));
        let x = settle(x);
        assert_eq!(x.problems.len(), 4, "{:?}", x.problems);
        for problem in &x.problems {
            assert!(!problem.message.contains('\n'), "{}", problem.message);
            assert!(problem.message.contains(r"\n"), "{}", problem.message);
        }
    }

    #[test]
    fn parent_cycles_end_and_are_dropped() {
        let mut x = FileExtraction::new();
        x.definitions.push(def("self", 0..1).with_parent("self"));
        x.definitions.push(def("a", 1..2).with_parent("b"));
        x.definitions.push(def("b", 1..2).with_parent("a"));
        x.definitions.push(def("hanger", 1..2).with_parent("a"));
        x.definitions.push(def("clean", 3..4));
        let x = settle(x);
        let ids: Vec<&str> = x.definitions.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["clean"]);
        assert_eq!(x.problems.len(), 4, "{:?}", x.problems);
    }

    #[test]
    fn a_long_chain_on_one_line_is_ordered_quickly() {
        // 100,000 definitions, each the parent of the next, all on the same line: only the
        // depth tiebreak orders them, and a walk per definition would take minutes.
        let n = 100_000;
        let mut x = FileExtraction::new();
        for i in (0..n).rev() {
            let d = def(&format!("c{i}"), 0..1);
            x.definitions.push(if i == 0 {
                d
            } else {
                d.with_parent(format!("c{}", i - 1))
            });
        }
        let started = std::time::Instant::now();
        let x = settle(x);
        assert!(started.elapsed().as_secs() < 10, "{:?}", started.elapsed());
        assert!(x.problems.is_empty());
        assert_eq!(x.definitions.len(), n);
        assert_eq!(x.definitions[0].id, "c0");
        assert_eq!(x.definitions[n - 1].id, format!("c{}", n - 1));
    }

    #[test]
    fn depth_follows_the_duplicate_that_is_kept() {
        // W encloses P and C on the same line; a second P further down is a duplicate. Whichever
        // order the pack writes them in, C keeps its parent and is kept.
        let first = def("P", 0..1).with_parent("W");
        // The later copy is top level: counting depth through it would tie C with P, and C,
        // whose id sorts first, would come before its parent and be dropped.
        let later = def("P", 5..6);
        for ps in [[first.clone(), later.clone()], [later, first]] {
            let mut x = FileExtraction::new();
            x.definitions.push(def("C", 0..1).with_parent("P"));
            x.definitions.extend(ps);
            x.definitions.push(def("W", 0..1));
            let x = settle(x);
            let ids: Vec<&str> = x.definitions.iter().map(|d| d.id.as_str()).collect();
            assert_eq!(ids, ["W", "P", "C"]);
        }
    }

    #[test]
    fn an_empty_id_is_dropped_and_flagged() {
        let mut x = FileExtraction::new();
        x.definitions.push(def("", 0..1));
        x.definitions.push(def("t:A", 1..2));
        let x = settle(x);
        assert_eq!(x.definitions.len(), 1);
        assert_eq!(x.definitions[0].id, "t:A");
        assert_eq!(
            x.problems,
            [Problem::new("a definition has an empty id; left out").at_line(0)]
        );
    }
}
