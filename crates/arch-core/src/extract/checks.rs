//! The checks core applies to every pack result: canonical order and the definition rules.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

use super::{Definition, FileExtraction, Problem};

/// A definition that has been kept.
struct Kept {
    /// Its index as the pack wrote it.
    written: usize,
    /// How many kept definitions enclose it through `parent` links.
    depth: usize,
}

/// Puts the definitions in canonical order and drops the ones that break the rules, each with a
/// [`Problem`]. Call sites keep naming the same definitions. See the module docs.
///
/// Ordering and dropping are one pass, because each depends on the other: depth decides which
/// copy of a repeated id comes first, and which copy is kept decides the depth of what it
/// encloses. Depth is only ever counted through definitions already kept, so running this on its
/// own result changes nothing.
pub(crate) fn settle(mut extraction: FileExtraction) -> FileExtraction {
    let written = std::mem::take(&mut extraction.definitions);
    let count = written.len();

    // First line, then the widest range first, so an enclosing definition comes before what it
    // encloses. Only definitions on exactly the same lines are left to order.
    let mut order: Vec<usize> = (0..count).collect();
    order.sort_by_key(|&i| (written[i].lines.start, Reverse(written[i].lines.end)));

    // The written index of each definition kept, in canonical order.
    let mut kept: Vec<usize> = Vec::with_capacity(count);
    let mut by_id: HashMap<&str, Kept> = HashMap::with_capacity(count);
    // For each index as the pack wrote it, its index in `kept`, if kept.
    let mut new_index: Vec<Option<u32>> = vec![None; count];
    let mut problems = Vec::new();

    let repeated = |def: &Definition| {
        format!(
            "definition {:?} is declared more than once; only the first is kept",
            def.id
        )
    };

    for same_lines in order.chunk_by(|&a, &b| written[a].lines == written[b].lines) {
        // Definitions with no parent or a kept one: the shallowest comes out first, then the
        // lowest id, then the first written.
        let mut ready = BinaryHeap::new();
        // The others, under the parent id each one waits for.
        let mut waiting: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut rejected: Vec<(usize, String)> = Vec::new();

        for &i in same_lines {
            let def = &written[i];
            if def.id.is_empty() {
                rejected.push((i, "a definition has an empty id; left out".to_owned()));
            } else if def.lines.start > def.lines.end {
                let message = format!(
                    "definition {:?} ends (line {}) before it starts; left out",
                    def.id,
                    u64::from(def.lines.end) + 1
                );
                rejected.push((i, message));
            } else if let Some(parent) = def.parent.as_deref() {
                match by_id.get(parent) {
                    Some(p) => ready.push(Reverse((p.depth + 1, def.id.as_str(), i))),
                    None => waiting.entry(parent).or_default().push(i),
                }
            } else {
                ready.push(Reverse((0, def.id.as_str(), i)));
            }
        }

        while let Some(Reverse((depth, id, i))) = ready.pop() {
            let def = &written[i];
            let outside = def.parent.as_deref().filter(|&parent| {
                by_id.get(parent).is_some_and(|p| {
                    let enclosing = &written[p.written].lines;
                    enclosing.start > def.lines.start || def.lines.end > enclosing.end
                })
            });
            let reject = if by_id.contains_key(id) {
                Some(repeated(def))
            } else {
                outside.map(|parent| {
                    format!("definition {id:?} lies outside its parent {parent:?}; left out")
                })
            };
            let placed = match (reject, u32::try_from(kept.len())) {
                (Some(message), _) => Err(message),
                (None, Err(_)) => Err(format!(
                    "definition {id:?} is past the {}th definition of the file; left out",
                    u32::MAX
                )),
                (None, Ok(at)) => Ok(at),
            };
            match placed {
                Err(message) => rejected.push((i, message)),
                Ok(at) => {
                    new_index[i] = Some(at);
                    kept.push(i);
                    by_id.insert(id, Kept { written: i, depth });
                    for child in waiting.remove(id).unwrap_or_default() {
                        ready.push(Reverse((depth + 1, written[child].id.as_str(), child)));
                    }
                }
            }
        }

        // Still waiting: the parent is missing, comes later, was left out, or is in a cycle.
        for (parent, children) in waiting {
            for i in children {
                let def = &written[i];
                let message = if by_id.contains_key(def.id.as_str()) {
                    repeated(def)
                } else {
                    format!(
                        "definition {:?} names {parent:?} as its parent, which is not a definition before it in this file; left out",
                        def.id
                    )
                };
                rejected.push((i, message));
            }
        }

        // By id, then as written: `waiting` has no fixed order of its own.
        rejected.sort_by_key(|&(i, _)| (written[i].id.as_str(), i));
        for (i, message) in rejected {
            problems.push(Problem::new(message).at_line(written[i].lines.start));
        }
    }

    let mut slots: Vec<Option<Definition>> = written.into_iter().map(Some).collect();
    extraction.definitions = kept.iter().filter_map(|&i| slots[i].take()).collect();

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

    extraction.problems.extend(problems);
    extraction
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

    fn ids(x: &FileExtraction) -> Vec<&str> {
        x.definitions.iter().map(|d| d.id.as_str()).collect()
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
        // The parent's id has a line break too: the "lies outside its parent" message prints both.
        x.definitions.push(def("outer\n", 0..2));
        // Built field by field: a reversed range is the point of this case.
        let reversed = std::ops::Range { start: 5, end: 3 };
        x.definitions.push(def("reversed\n", reversed));
        x.definitions
            .push(def("orphan\n", 6..7).with_parent("missing\n"));
        x.definitions
            .push(def("outside\n", 1..9).with_parent("outer\n"));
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
            assert_eq!(ids(&settle(x)), ["W", "P", "C"]);
        }

        // The same, with copies that start together and differ in width: the wider one is kept.
        let wide = def("P", 0..3).with_parent("W");
        let narrow = def("P", 0..1);
        for ps in [[wide.clone(), narrow.clone()], [narrow, wide]] {
            let mut x = FileExtraction::new();
            x.definitions.push(def("C", 0..3).with_parent("P"));
            x.definitions.extend(ps);
            x.definitions.push(def("W", 0..3));
            assert_eq!(ids(&settle(x)), ["W", "P", "C"]);
        }

        // A copy left out for its parent does not take the id: the other copy is kept.
        let outside = def("P", 1..2).with_parent("W");
        let inside = def("P", 1..2).with_parent("V");
        for ps in [[outside.clone(), inside.clone()], [inside, outside]] {
            let mut x = FileExtraction::new();
            x.definitions.push(def("V", 0..2));
            x.definitions.push(def("W", 0..1));
            x.definitions.extend(ps);
            let x = settle(x);
            assert_eq!(ids(&x), ["V", "W", "P"]);
            assert_eq!(x.definitions[2].parent.as_deref(), Some("V"));
        }
    }

    #[test]
    fn copies_on_the_same_lines_keep_the_shallowest() {
        // Z and C are both one level down, so the id orders them. Counting C through the nested P
        // would put it after Z.
        let nested = def("P", 0..1).with_parent("W");
        let top = def("P", 0..1);
        for ps in [[nested.clone(), top.clone()], [top, nested]] {
            let mut x = FileExtraction::new();
            x.definitions.push(def("Z", 0..1).with_parent("W"));
            x.definitions.push(def("C", 0..1).with_parent("P"));
            x.definitions.extend(ps);
            x.definitions.push(def("W", 0..1));
            let x = settle(x);
            assert_eq!(ids(&x), ["P", "W", "C", "Z"]);
            assert_eq!(x.definitions[0].parent, None);
        }
    }

    #[test]
    fn a_child_of_a_kept_parent_is_kept() {
        // One copy of C is in a cycle with B, the other is inside A. The copy inside A is kept,
        // so B, which names C, is kept too.
        let mut x = FileExtraction::new();
        x.definitions.push(def("C", 0..1).with_parent("B"));
        x.definitions.push(def("B", 0..1).with_parent("C"));
        x.definitions.push(def("C", 0..1).with_parent("A"));
        x.definitions.push(def("A", 0..1));
        let x = settle(x);
        assert_eq!(ids(&x), ["A", "C", "B"]);
        assert_eq!(x.definitions[1].parent.as_deref(), Some("A"));
        assert_eq!(x.problems.len(), 1, "{:?}", x.problems);
    }

    #[test]
    fn depth_counts_every_kept_ancestor() {
        // All on one line: A is two levels down, so it comes after Z, which is one level down.
        let mut x = FileExtraction::new();
        x.definitions.push(def("A", 0..1).with_parent("M"));
        x.definitions.push(def("Z", 0..1).with_parent("W"));
        x.definitions.push(def("M", 0..1).with_parent("W"));
        x.definitions.push(def("W", 0..1));
        assert_eq!(ids(&settle(x)), ["W", "M", "Z", "A"]);

        // A and B share their lines, and their parents are on wider ones: A is still the deeper.
        let mut x = FileExtraction::new();
        x.definitions.push(def("A", 0..1).with_parent("I"));
        x.definitions.push(def("B", 0..1).with_parent("O"));
        x.definitions.push(def("I", 0..2).with_parent("O"));
        x.definitions.push(def("O", 0..3));
        assert_eq!(ids(&settle(x)), ["O", "I", "B", "A"]);
    }

    #[test]
    fn the_first_written_copy_is_kept() {
        // The two copies differ only in their label, so nothing but the written order is left.
        let mut x = FileExtraction::new();
        for label in ["first", "second"] {
            let mut d = def("P", 0..1);
            d.label = label.to_owned();
            x.definitions.push(d);
        }
        let x = settle(x);
        assert_eq!(x.definitions.len(), 1);
        assert_eq!(x.definitions[0].label, "first");
    }

    #[test]
    fn problems_on_the_same_lines_come_out_by_id() {
        // Enough of them that an unsorted hash map would not give this order by chance.
        let mut x = FileExtraction::new();
        for i in (10..30).rev() {
            x.definitions
                .push(def(&format!("d{i}"), 0..1).with_parent(format!("missing{i}")));
        }
        let expected: Vec<Problem> = (10..30)
            .map(|i| {
                Problem::new(format!(
                    "definition \"d{i}\" names \"missing{i}\" as its parent, which is not a definition before it in this file; left out"
                ))
                .at_line(0)
            })
            .collect();
        assert_eq!(settle(x).problems, expected);

        // Two copies of each id, waiting on different parents: the first written comes out first.
        let mut x = FileExtraction::new();
        let mut expected = Vec::new();
        for i in 10..30 {
            for parent in [format!("m{i}a"), format!("m{i}b")] {
                expected.push(
                    Problem::new(format!(
                        "definition \"d{i}\" names {parent:?} as its parent, which is not a definition before it in this file; left out"
                    ))
                    .at_line(0),
                );
                x.definitions
                    .push(def(&format!("d{i}"), 0..1).with_parent(parent));
            }
        }
        assert_eq!(settle(x).problems, expected);

        // A copy of a kept id is reported as a repeat, even when its parent is missing too.
        let mut x = FileExtraction::new();
        x.definitions.push(def("P", 0..1).with_parent("missing"));
        x.definitions.push(def("P", 0..1));
        assert_eq!(
            settle(x).problems,
            [
                Problem::new("definition \"P\" is declared more than once; only the first is kept")
                    .at_line(0)
            ]
        );
    }

    #[test]
    fn a_definition_that_breaks_several_rules_reports_the_first() {
        // The rules in order: empty id, reversed range, repeated id, parent.
        let reversed = std::ops::Range { start: 5, end: 3 };
        let cases = [
            (
                vec![def("", reversed.clone())],
                "a definition has an empty id; left out",
                5,
            ),
            (
                vec![def("", 0..1).with_parent("missing")],
                "a definition has an empty id; left out",
                0,
            ),
            (
                vec![def("Q", reversed.clone()).with_parent("missing")],
                "definition \"Q\" ends (line 4) before it starts; left out",
                5,
            ),
            (
                vec![def("P", 0..1), def("P", reversed)],
                "definition \"P\" ends (line 4) before it starts; left out",
                5,
            ),
            (
                vec![
                    def("O", 0..1),
                    def("P", 0..9),
                    def("P", 3..4).with_parent("O"),
                ],
                "definition \"P\" is declared more than once; only the first is kept",
                3,
            ),
        ];
        for (definitions, message, line) in cases {
            let mut x = FileExtraction::new();
            x.definitions = definitions;
            assert_eq!(settle(x).problems, [Problem::new(message).at_line(line)]);
        }
    }

    #[test]
    fn small_files_settle_in_one_pass() {
        // Every file of four definitions on one line, over three ids and any parent among them:
        // a second pass changes nothing, and nothing is dropped while its parent is kept.
        const IDS: [&str; 3] = ["A", "B", "C"];
        let choices = IDS.len() * (IDS.len() + 1);
        for code in 0..choices.pow(4) {
            let mut x = FileExtraction::new();
            for place in 0..4 {
                let choice = code / choices.pow(place) % choices;
                let d = def(IDS[choice % IDS.len()], 0..1);
                x.definitions.push(match choice / IDS.len() {
                    0 => d,
                    p => d.with_parent(IDS[p - 1]),
                });
            }
            let written = x.definitions.clone();
            let once = settle(x);
            assert_eq!(settle(once.clone()), once, "{written:?}");
            let kept = ids(&once);
            for d in &written {
                let parent_kept = d.parent.as_deref().is_none_or(|p| kept.contains(&p));
                assert!(
                    !parent_kept || kept.contains(&d.id.as_str()),
                    "{d:?} in {written:?}"
                );
            }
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
