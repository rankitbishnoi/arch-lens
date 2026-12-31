//! Queries over the merged graph: the generated code in the index joined with the meaning layer
//! committed under `.arch/`, answered as bounded slices so that nothing loads a whole
//! repository (decision log O9a).
//!
//! # What there is
//!
//! - [`Query::level1`]: Levels 0 and 1. The actors, external systems, infrastructure and edges
//!   of `system.json`, and one box per container with the files, types and callables it claims
//!   through its `paths` globs, plus an Unassigned box for code no container claims.
//! - [`Query::level1_with_changes`]: the same against a base list, with what changed on each
//!   container, on the folded ones and in all (see Diffs, Level 1).
//! - [`Query::group`]: a container's screen ([`UNASSIGNED`] for the Unassigned box) and each
//!   directory group under it (see Screens).
//! - [`Query::members`]: what is declared directly under one definition: a type's nested types
//!   and callables, or a method's local classes.
//! - [`Query::more`]: the boxes any of those screens folded past its cap, a page at a time.
//! - [`Query::flow`]: one flow's steps in order, each end looked up: generated code (with its
//!   path and container), a `system.json` entry, or missing. A missing end that a ticket plans
//!   to add is still missing, and names the ticket (decision log 29). The annotations of the
//!   step ends come once, by node id, in [`FlowSlice::annotations`].
//! - [`Query::ticket`]: one ticket record's planned nodes and flows, each marked as existing,
//!   planned or missing.
//! - [`Query::search`]: the index's text search (decision log O9g), each hit with its
//!   container; the hits' annotations come once, by node id, in [`SearchResults::annotations`].
//! - [`Query::diff`]: what differs between two lists: files, definitions, annotations, flows and
//!   `system.json`, and every parent that holds a change (see Diffs).
//! - [`Query::validate`]: what in the `.arch` files does not hold: files that cannot be used, flow
//!   steps and annotations whose node is not there (see Validation).
//! - [`Query::check`]: a ticket's plan held against what its branch changed, together with that
//!   validation (see Checks).
//!
//! Not here yet: lines between boxes, change counts below Level 1 and on pages, planned nodes on
//! these screens, and groups under inferred build units. A diff does not cover calls yet.
//!
//! # Screens
//!
//! Every screen orders its boxes one way, which no shade can change: by connections (none until
//! lines arrive), then size (types plus callables in the box), largest first, then label, id and
//! path, so no two boxes tie (decision log 29). It shows the first [`MAX_BOXES`] and folds the
//! rest into [`More`], with their totals; [`Query::more`] pages through them [`PAGE_BOXES`] at a
//! time, in the same order, given the screen's [`Snapshots`]. When either list has been indexed
//! again or the index replaced since, the answer is [`QueryError::Stale`]: ask for the screen
//! again. A working tree's `system.json` is part of the snapshot too, but only as it was read:
//! the edited file counts once the list's meaning is read again (it is kept until the list is
//! indexed again, or until the cache lets it go). Other meaning files (annotations, flows) are
//! not part of it. On Level 1 the Unassigned box never folds;
//! past the cap it keeps its place and 29 containers show beside it.
//!
//! A container's screen is the directory tree of the files it claims, from the repository root,
//! with every chain of directories that hold no files and one child folded into one box: its
//! id is the deepest directory of the chain, its label the chain relative to the screen above
//! (`main/java/com/acme/articles`). A directory that holds files is never folded past. The
//! container's own screen is its root folded the same way, and each screen carries its
//! breadcrumbs. A group screen shows its child groups, the top-level types of the files directly
//! in it, and one file box per file with top-level callables (counted, not listed). A type held
//! at several paths shows in each directory that holds it. A group's boxes are ordered from a
//! narrow read of its direct files' definition rows, which repeats the structural checks a
//! whole-file load makes (consecutive keys, each parent an earlier definition, known kinds) and
//! checks each file's counts against its summary, which has a checksum of its own; the files
//! whose boxes are shown are then loaded whole and checked (in both lists, for a box in both),
//! and a box that disagrees with its checked file is damage. Definitions outside the shown boxes
//! stay unchecked: a row changed among them (moved to another parent, a kind swapped for another
//! row's, an id or label edited) can change the order, which boxes exist past the cap, and the
//! folded totals ([`More`], [`Page::total`]), and nothing shown; a page's boxes are checked when
//! the page is asked for. The order is worked out once per group and kept in the
//! [`QueryCache`], so pages read no rows again.
//!
//! One screen's boxes may take at most [`MAX_SCREEN_BYTES`] while they are worked out, counted
//! (not as the allocator counts them) before each is made: each box's id and label and a fixed
//! cost per box; a file's path once, however many boxes it holds; a child group's own path; and
//! each stored file's top-level types and their join keys, read once per call however many paths
//! hold the file. A container's directory tree, which every one of its screens is built on, may
//! take at most [`MAX_TREE_BYTES`]; it keeps each directory's name, not its path, so a deep chain
//! costs its length. Past either, the answer is [`QueryError::ScreenTooLarge`]: a directory of
//! very many paths, a file or definition with very many top-level children, or a container of
//! very many files. A group's order is kept; a definition's screen is worked out again for each
//! page.
//!
//! [`Query::members`] reads the definition at the first of the paths looked up for it, in path
//! order; as for [`StepEnd::path`], for a node in more than 16 stored files which paths those
//! are depends on the order the files were stored in.
//!
//! Each screen, Level 1 included, takes an optional base list (decision log O4). Both lists are
//! read in one transaction, each with its own meaning; sizes and folding come from both
//! together, a box's size is the larger of its two, its counts are the list asked about's (the
//! base list's when only there), and [`Presence`] says which list holds it.
//!
//! # Diffs
//!
//! [`Query::diff`] compares two lists by definition: added, modified (another signature, body
//! hash or annotation), removed, or renamed (the same id and content at another path, or another
//! id: see Renames below); and by what the meaning layer declares (see The meaning layer below).
//!
//! **Which files.** Between two commits, the files git reports as changed between the commits
//! the lists were indexed from. With the working tree on either side, the paths whose git blob
//! id differs between the two stored lists: no file is read again, and the answer is about the
//! working tree as it was indexed. Only changed files' definitions are read. Each changed file
//! is in [`Diff::files`], also when none of its definitions differ (decision log 25); the
//! exception is under "What it cannot tell".
//!
//! **The same id in several files.** The same path matches first. Then, when one copy is left on
//! each side, it moved; with more, each place stands on its own. [`NodeDiff::still_held`] says
//! that the other list holds the id somewhere else.
//!
//! **Renames.** A definition's id holds its name, so a renamed one is removed and added. The two
//! are paired when they have the same body hash, something links them, and neither has another
//! candidate; [`NodeDiff::linked_by`] says what the link was, since a body may be shared by
//! chance: every empty method has the same one.
//!
//! - Two callables of one sort (a constructor is not a method) are linked by the same parent (or
//!   one that moved or was renamed itself), by the same file, or by the same name when what is
//!   around each is in both lists.
//! - Two types also need members in common, because every type with no fields has the same hash.
//!   Under one name, one member has to be the same. Under two names, each needs the same signature
//!   but for the name, and the same members as the other, with more than half of them the same:
//!   classes that implement one interface have the same members too. A member is the same when it
//!   has the same name, parameter types and body, or signature when it has no body. Two types
//!   without members pair only under one name with one signature. Types that moved and have
//!   the same name, signature and members are paired first, by name, however many are alike. A
//!   nested type also needs one of the links a callable does, any name.
//! - What is under a renamed type goes with it by its place there, also when its body changed.
//! - [`NodeDiff::fields`] says what else changed. The signature is left out only when nothing but
//!   the definition's own name differs, and that is in it once. So a signature that names the
//!   renamed type itself, such as `Order copy()` in `Order` or `Order implements Comparable<Order>`,
//!   is listed as changed: core cannot tell such a name from one in an annotation's text. The
//!   parameter types in a callable's id count as its signature too, since an import can change
//!   what a type written the same way is.
//!
//! Nothing that cannot be compared is paired, nor anything in a file with a problem, stored by
//! two pack versions, or whose id the other list still holds. All of these still count as
//! candidates. Of the types that are not paired first, past 16 with one body and one name, or
//! 256 with one body and one set of members, none is paired.
//!
//! **What cannot be compared** is [`NodeChange::NotComparable`], never added or removed. A
//! definition missing on one side is that when its file there has any problem, its pack failed,
//! the file exists but is not indexed, or another pack version stored it; and when its file is
//! gone while a new file with the same name or namespace cannot be fully read. So is a
//! definition on both sides whose hashes come from two pack versions and differ, and one whose
//! body hash differs while a file with a problem lost something under it that the other side has,
//! since a definition left out has its text counted in the body around it. A problem can also give
//! a definition another id: after an unclosed brace, the methods that follow read as members of
//! the class before them. So a definition that only a file with a problem has is not comparable
//! when that file's other version has a definition of the same name and kind that this one lacks;
//! and one that both have, but that differs, is not comparable in the same case, since it may be
//! the missing one under this one's id. Problems belong to a file, not a
//! definition, so a definition really deleted from a file with a problem shows as not comparable
//! too.
//!
//! **The meaning layer.** Each side is read with the meaning its list goes with.
//!
//! - *Annotations* are held against each other by node id, those of a renamed definition by its
//!   two ids. A change marks the definition as [`NodeChange::Modified`] with
//!   [`ChangedField::Meaning`], and so everything around it, though its file did not change; a
//!   renamed one stays renamed, and one that came or went stays so. One left behind under the old
//!   id is lost to the definition. Approvals and links to tickets and pull requests are
//!   bookkeeping: [`Diff::annotations`] lists a change in them as
//!   [`DeclaredChange::Bookkeeping`], and it marks nothing. The same holds for a flow's approvals
//!   and tickets.
//! - *Flows* are held against each other by id, whichever file declares them. A step is the same
//!   when its ends and label are; between the same ends with another label it is modified. Of
//!   several alike, the first goes with the first. A flow whose steps only run in another order is
//!   modified. No parent is marked, since a flow is in no box.
//! - *`system.json`*: actors, external systems, containers and infrastructure by id, relations by
//!   both ends and what they say. A change marks the system.
//! - *What cannot be compared.* What a file declares on one side is [`DeclaredChange::NotComparable`],
//!   never removed or added, when that file cannot be read or parsed on the other side, or is past
//!   what one snapshot reads (see Bounds). So is an annotation or a flow missing on a side that
//!   could not use a file that may declare it, when the other side does not have that trouble with
//!   the file too: it may have moved there. A file neither side can use is only a problem.
//!
//! **Level 1.** [`Query::level1_with_changes`] works out the same diff, and keeps only its counts
//! in the [`QueryCache`], for the last four pairs of lists. They are kept under both lists and a
//! digest of the meaning files as they were read, so they are never shown for another reading.
//! A diff that is refused is remembered too, and Level 1 then says why it has no counts.
//! [`Query::level1`] never works out a diff.
//!
//! **Parents.** Each change counts once in every definition, directory and container around it
//! and in the system, on both sides of a move or a rename ([`Diff::parents`]). So does each changed
//! file, in the directories and containers that hold it and in the system ([`ParentDiff::files`]):
//! a changed import, or a new file too large to index, marks them though no definition says so.
//! With the working tree, a new file that was not indexed is not seen at all (see below).
//!
//! A diff may take at most [`MAX_DIFF_BYTES`], counted as a screen's budget is: what its answer
//! holds, and the signatures compared; working copies and the allocator can take it to about
//! three times that. It may read at most [`MAX_DIFF_READ_BYTES`] of stored files, counting a file
//! once for each changed path that holds it. Past either, [`QueryError::DiffTooLarge`]: its lists
//! are never cut short. A changed file lists at most [`MAX_PROBLEMS`] of its problems, with the
//! total.
//!
//! The meaning layer's lists count in the same budget (the problems do not: the `.arch` files
//! they quote are bounded, see Bounds). The stored files read to mark annotated definitions count
//! in the reading budget; they are looked up at up to 16 paths for each definition. So do the
//! annotations of a renamed definition, each time a rename has them compared.
//!
//! What it cannot tell:
//!
//! - A change in a module file's own `module` or `description`, in `config.json`,
//!   `approvers.json` or a ticket record: none of these is in the graph. Nor an annotation or a
//!   flow that another file declared first ([`Problem::DuplicateAnnotation`],
//!   [`Problem::DuplicateFlow`]), or a second container with the id of an earlier one.
//! - An `.arch` file replaced by a symbolic link, which is never read: what it declared shows as
//!   removed.
//! - Containers in another order in `system.json`, though the first that claims a file gets it.
//! - That a flow's step names a renamed definition: with the new id it is another step.
//! - An annotation or flow that moved into a file that neither side can use shows as removed, and
//!   a list in another order (tags, say) as changed.
//! - A change in the annotation of a definition at more than 16 paths: it is listed, and marks
//!   only the paths looked at.
//! - A change outside every definition, such as an import that brings in another class of the same
//!   name, changes no node and marks no definition. The file is in [`Diff::files`], and marks its
//!   directories and container.
//! - A rename that also changed the body, or that moved a callable to another file under another
//!   name, shows as removed and added. So does a type whose fields or signature
//!   changed with its name, which a logger field that names the class is enough for, and one that got a member along with its new
//!   name.
//! - A class that moved to another package, whose methods take types it now has to import, has
//!   other parameter types in all their ids, so it can show as removed and added with them. So can
//!   one with a single method that was renamed on the way.
//! - Whether a signature changed besides the name, when the name has a `$` in it or is also a word
//!   of a parameter type's package: it is then listed as changed.
//! - Two types whose only member is trivial, such as a private constructor, and whose signatures
//!   are alike, show as renamed when one goes and the other comes.
//! - Two callables that share a short body and a link, one deleted and one written in its place,
//!   show as renamed.
//! - Symbolic links and submodules are never read. Between two commits, changed ones are counted
//!   ([`Diff::changed_links`]); with the working tree they are not seen.
//! - With the working tree, a changed file that neither list holds: `other_files` is `None`, and
//!   a new file too large to index is not in [`Diff::files`] and marks no parent, and a definition
//!   that moved into it shows as removed.
//! - With active git filters or a sparse checkout, unchanged working-tree files can show as
//!   modified or removed ([`Problem::WorktreeNotAsCommitted`]). Files in a working-tree folder
//!   that cannot be read show as removed, and new ones there not at all, with no warning. In a folder
//!   whose path on disk is longer than the system takes, files that were there before show as not
//!   comparable, and new ones not at all.
//! - A definition that moved into a file with a problem that was there before, or into a new one
//!   with another name and namespace, shows as removed. The other way round, one that moved out of
//!   such a file shows as added.
//! - A problem can make a pack read a definition nobody wrote, which shows as added.
//! - Source that a pack accepts and the compiler would not is read as written. A lone `@` above a
//!   Java method makes it a constructor, so the method shows as removed and a constructor as
//!   added.
//! - When a file with a problem declares one id twice, only the first is compared, so a second one
//!   typed above it shows as modified.
//! - What a pack reads as a comment. Java allows Unicode escapes anywhere, so one can end a
//!   comment that the Java pack takes to go on; the code after it changes no node.
//! - Text that a file with a problem gained and could not read is counted in the body around it,
//!   which then shows as modified.
//! - An id that counts, such as that of a Java local class, shifts when an earlier one is added,
//!   so the later ones show as modified.
//! - Two bodies with the same 64-bit hash.
//!
//! # Validation
//!
//! [`Query::validate`] checks one list and the `.arch` files that go with it.
//!
//! - *Files.* Every file of the six kinds that cannot be read or does not match its schema is in
//!   [`Validation::files`], with where and what the error is. A file gives its first error only.
//! - *Steps and annotations.* An id is there when the list holds a definition with it or
//!   `system.json` declares it. One a ticket plans to add is still missing, and names the ticket.
//! - *New ids.* With a base list, and only when something is missing, the two lists are compared, and
//!   a missing id that was renamed since names what it became ([`MissingNode::renamed_to`]). For a
//!   check of a branch the base is its merge-base with the default branch. An id that the base does
//!   not hold either gets none. A diff that is refused leaves the rest of the report as it is, and
//!   [`Renames::NotCompared`] says why.
//!
//! **In doubt.** A missing id is not said to be gone when something that could not be read may have
//! it ([`MissingNode::doubt`]): `system.json` when that cannot be used; what a diff with the base
//! calls not comparable; and a source file that was not fully read (it has a problem, its pack
//! failed, or it is not in the list) when that file declares the id's namespace or its name is a
//! word of the id. An id's namespace is the longest one any file of the list declares that the id
//! starts with. The finding stays in the report. A name in doubt can have a new id too.
//!
//! What this cannot reach is a definition in such a file under another name than its own, when the
//! file's namespace is not known either, or was read wrong because of the problem. No doubt is marked
//! then, but every file that was not fully read is in [`Validation::unread_sources`]. So an id without
//! a doubt is known to be gone only when the total there, `unchecked_sources` and `skipped_paths` are
//! all 0.
//!
//! **Bounds.** Each list of findings stops at [`MAX_FINDINGS`], and all lists together at
//! [`MAX_VALIDATION_BYTES`]: files first, in at most half of it, then steps, then annotations, each
//! finding with its entry in [`Validation::missing`] or not at all, then the unread sources and the
//! problems. [`Validation::summary`] counts all findings, listed or not. Looking for doubts reads at most [`MAX_VALIDATION_READ_BYTES`] of stored files, those that
//! match an id first; an id that a file past it may hold is in doubt. The diff has its own limits.
//!
//! What it cannot tell:
//!
//! - Code in a language no pack reads: ids for it are reported as missing. So is code in a language
//!   of which neither list holds a single file, though its files may only be too large.
//! - Definitions behind a symbolic link or in a submodule, and those in a working-tree folder that
//!   cannot be read, are reported as missing. So are those a sparse checkout leaves out, but then
//!   [`Problem::WorktreeNotAsCommitted`] says so.
//! - Members that only the compiler or a tool writes, such as a record's accessors or Lombok's
//!   getters: they are in no list, so ids for them are reported as missing.
//! - Files left out of indexing on purpose count as not indexed.
//! - A pack whose ids do not start with the namespace of their file: only the file's name can then put
//!   an id in doubt.
//! - Renames the diff does not pair (see Diffs, Renames) give no new id.
//! - The steps of a flow, and an annotation, that another file declared first.
//! - What an `.arch` file declares that is a symbolic link, in a linked folder or in a submodule: it
//!   is never read, and not counted.
//! - Whether a relation in `system.json` names entries that exist, and files under `.arch/` whose
//!   name is of none of the six kinds.
//! - With the working tree, the list is as it was last indexed and the `.arch` files as the first call
//!   after that read them: index it again before validating.
//!
//! # Checks
//!
//! [`Query::check`] holds the plan of a ticket record against what changed since the base, and says
//! what is planned and not built, and what is built and not planned. It decides nothing about what
//! blocks.
//!
//! **What it is measured against.** [`check_inputs`] works out the default branch, the merge-base
//! with it and the ticket's key; the caller indexes the base and the source, then checks. The answer
//! repeats all of it, with who named the branch, because a branch can change `defaultBranch` or
//! `tickets.keyPattern` for itself.
//!
//! **What changed** is what [`Query::diff`] says changed: definitions added, modified, removed or
//! renamed, flows, annotations and the entries of `system.json`. A changed file that shows no changed
//! definition is in [`Check::files`], and so is one that could not be fully compared, whatever it shows,
//! since it may hold definitions that no pack could read.
//!
//! **Changed lines** only add a weaker "touched", for a definition that the diff finds the same: a
//! comment in it was edited, say, or it moved within its file. Of two that changed places, the line diff
//! may mark only the one that was moved past. A line belongs to the innermost
//! definition over it, or to each of those that share it, so the text between two methods is their
//! type's. Ranges are those of [`Hunk`](crate::git_reader::Hunk), on both sides. A type is touched when
//! something in it is, and [`Check::unplanned`] names only the innermost ([`Changed::Touched`]).
//!
//! Every file that both sides have is compared, in path order, within one limit on the work of all of
//! them together: 8,000,000,000 units, about 20 to 25 s in a release build. A file takes 75,000, 2 for
//! each byte, 25 for each line and 20 for each byte of a blank line of both sides (and each carriage
//! return or form feed elsewhere), and the two amounts that limit a single line diff (see "Limits" in the
//! [git reader's docs](crate::git_reader)), the second divided by 16. One that does not fit in what is
//! left is left out and the next is tried. After them at most 1 GiB of stored files is loaded, to find
//! whose the lines are, where each step out from an edited definition counts as 8 bytes.
//! [`Check::not_by_line`] names each file left out, with the reason; no change to the code is lost with
//! it, since those come from the diff. Not counted: opening the folders above a file in the working tree,
//! which takes minutes for thousands of changed files in very deep folders.
//!
//! **Each plan entry** gets one [`PlanOutcome`], from whether each list holds its id and then from the
//! diff:
//!
//! | Planned | At the base | At the source | Outcome |
//! |---|---|---|---|
//! | add | no | yes | built |
//! | add | no | yes: renamed from an id that the plan does not remove | built another way |
//! | add | yes | yes, changed, or one more or one fewer copy | built another way |
//! | add | yes | yes, the same or only touched | not built |
//! | add | either | no | not built |
//! | modify | yes | yes, changed, moved, with changes in it or only touched | built |
//! | modify | yes | yes, one more or one fewer copy | built another way |
//! | modify | yes | yes, the same | not built |
//! | modify | no | yes | built another way |
//! | modify | yes | no: renamed | built another way |
//! | modify | yes | no | not built |
//! | remove | yes | no: renamed | built if the plan adds the new id, else built another way |
//! | remove | yes | no | built |
//! | remove | either | yes | not built |
//! | modify, remove | no | no | not built |
//!
//! It is unsure instead when the diff could not compare the definition, when an id that neither side
//! has may be in a file that could not be read (as for a missing id, see Validation; and as there, the
//! files it could not be held against are in [`Check::unread_sources`]), when a file may
//! be missing from a sparse checkout, when one to remove is gone and the working tree has a new or
//! changed file that was not indexed. So it is when the definition to modify is the same and the lines
//! of its file were not compared, or an edit on its lines is also on those of a definition that
//! changed, or changed how lines end: none of these say that anybody worked on it. An edit over lines that
//! end in different ways counts as such a change too, though it may be more: the last two of a file with
//! no final newline, say.
//!
//! An id that is still there is never removed, whatever else is unsure. A record has no list for
//! renames, so the old id under `remove` with the new one under `add` is how a rename is planned. When
//! the plan does not remove the old id, the new one is built another way, since the old one is gone and
//! nobody planned that; [`PlanEntry::renamed`] names both. An id in two lists is judged once for each.
//! Several files can declare one id: [`PlanEntry::places`] says where it changed. A new copy beside the
//! one to add, or of an id that the base has, is listed as not planned, and so is a copy that went and
//! was not to be removed.
//! An edit to nothing but the annotation counts as a modification, and [`Happened::Annotated`] says so.
//! So does one to nothing but a comment or the layout, with [`Happened::Touched`]:
//! [`CheckSummary::built_touched`] counts those, for a caller that wants more than that.
//!
//! A planned type is built when only something in it changed, but planning it does not cover its
//! members: each is listed as not planned, with `under_planned` when the type was added, removed or
//! renamed. Whether one is inside the other is told by their lines, so a member that lies wholly on
//! the first or last line of its type is not marked. A relation in `system.json` has no id to plan, so
//! it is listed too, marked when the plan names one of its ends.
//!
//! **Unassigned code** is a file that is new, or has a new definition, and that no container claims.
//!
//! **When it cannot do its job** it says so and still gives the validation: [`Comparison`] says that
//! there is no base or that the diff was refused, and every entry is then unsure; [`TicketState`] says
//! why there is no plan, and every change is then not planned. An error is only what gives no answer at
//! all, such as a list that is not indexed. [`Check::complete`] is `false` whenever something was not
//! compared, read or listed. It does not cover what a check cannot tell, below.
//!
//! **Bounds.** Each list stops at [`MAX_FINDINGS`], and all but the validation's together at
//! [`MAX_VALIDATION_BYTES`], the plan first and what was only touched last; [`Check::summary`] counts everything. The validation has
//! its own room and is what [`Query::validate`] gives. Only past [`MAX_VALIDATION_READ_BYTES`] can the
//! two differ in which files were looked at first, since the planned ids are looked for too.
//!
//! What it cannot tell, also when [`Check::complete`] is `true`:
//!
//! - Everything a diff cannot tell (see Diffs), and that an id was at the base only in a file that
//!   could not be read there and has gone since: it is then not built, as one that never was.
//! - What is in a source file that could not be fully read and did not change. It may hold a copy of an
//!   id that seems to be removed, or to be new.
//! - An edit outside every definition, such as one to an import, in a file that also shows a changed
//!   definition: only a file that shows none is listed for it. A documentation comment that a language
//!   pack leaves outside its definition is the type's around it, or outside every definition.
//! - An edit to a type's own lines right beside something in it that changed or was edited: it counts
//!   for that.
//! - Which of two definitions that changed places was moved: the line diff marks one, so the other reads
//!   as unchanged, and a plan to modify the marked one is built, as `touched`.
//! - An edited comment in one copy of a planned id when another copy was removed, or, for a type, when
//!   all that changed is something in another copy.
//! - What an edit meant. One to a comment meets a plan to modify, as `touched`.
//! - A container is an entry of `system.json`: planning to modify it is not met by a change in its code.
//! - An entry of `system.json` whose id does not start with `sys:`, `infra:` or `ext:` meets no plan: a
//!   planned id with another start is taken for a definition's. A change to such an entry is listed.
//! - A plan's own changes: the record is read at the source, where the branch may have edited it.
//! - Bookkeeping, `approvers.json`, `config.json` and other tickets' records: changes in them are not
//!   listed, and between two commits only count in [`Check::other_files`].
//! - With the working tree: a file that the base has and no list held, such as one too large to index,
//!   when it is deleted or replaced by a link, and any new link.
//! - Whether the default branch is the right one when nobody named it: with no `HEAD` at `origin`, a
//!   branch called `main` is taken for it. A caller that has to be sure names the branch.
//! - With a shallow clone ([`CheckInputs::shallow`]), whether a newer merge-base was not fetched.
//!
//! # One snapshot per call
//!
//! Each call answers from one read transaction on its list (a diff from several, each checking
//! that neither list has moved), and its meaning comes from the commit that list was indexed from, so code and meaning always describe
//! the same tree. A working-tree list's meaning is read from disk by the first call after the
//! list is indexed, and kept with the [`QueryCache`] until it is indexed again; claims worked out
//! from it keep the meaning they were worked out from, and are kept under its `system.json`
//! digest, so a `system.json` edited on disk in the meantime is never read against them, nor
//! against a directory tree worked out from them. Every answer carries its [`Snapshot`]. If a
//! list is replaced while a call runs, the call starts again, up to three times
//! ([`QueryError::Changing`], naming the list that moved). Index errors pass through unchanged: on
//! [`IndexError::Rebuilt`], index the sources again, as the index docs say.
//!
//! # Containers and claims
//!
//! A container's `paths` are gitignore-style globs, as [`PathFilter`](crate::git_reader::PathFilter) reads them: `**` crosses
//! folders, and a pattern without a `/` matches a file name at any depth. A file belongs to the
//! first container, in `system.json` order, that claims it; a later container that claims it
//! too is reported. A container with no `paths` claims nothing. A pattern that cannot be read
//! makes its container claim nothing, and so does one longer than [`MAX_PATTERN_BYTES`]. At
//! most [`MAX_PATTERNS`] patterns count, in file order. A container whose id is longer than
//! [`MAX_CONTAINER_ID_BYTES`] claims nothing, and its patterns are not read or counted.
//!
//! # Bounds
//!
//! At most [`MAX_BOXES`] boxes on a screen and [`PAGE_BOXES`] on a page, in the one order. Lists
//! that come from committed files (steps, plan entries, `system.json` entries) stop at
//! [`MAX_ITEMS`], problems at [`MAX_PROBLEMS`], the tickets named on one flow end at
//! [`MAX_PLANNED_BY`], each with its total. An annotation is carried once per answer, however
//! many step ends or hits are its node. One snapshot reads at most [`MAX_MEANING_FILES`] meaning
//! files and about [`MAX_MEANING_BYTES`] of them (their paths count too). A flow end or search
//! hit looks at up to 16 paths that hold its node, in path order, taken from the first 16
//! stored files that hold it, so a node held at more paths than that may have containers its
//! `also_in` leaves out. A container whose id is [`UNASSIGNED`] or repeats an earlier one's
//! claims nothing and has no box, so screens are addressed by container id without doubt.
//! Errors that echo a container, directory or id a caller sent cut it to 100 characters.
//!
//! Core puts no bound of its own on an id's length: language packs bound ids (the Java pack at
//! 16 KiB). The git reader lists no path over 4,096 bytes. One screen or page holds at most its boxes'
//! ids, labels and paths, and the annotations of its node boxes (within the meaning budget below);
//! breadcrumbs carry each step's relative label and the screen's id once.
//!
//! Text in an answer (ids, labels, annotations, problem messages) comes from the repository as
//! written; a presenter escapes it.
//!
//! [`IndexError::Rebuilt`]: crate::index::IndexError::Rebuilt

mod check;
mod claims;
mod diff;
mod meaning;
mod screens;
mod tree;
mod validate;
mod views;

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::git_reader::{ReaderHandle, Source};
use crate::index::{Index, IndexError, list_name};
use crate::schema::{Annotation, FlowType, Infra, SystemEdge, SystemEntry};

pub use check::{
    BaseCommit, BranchFrom, Changed, Check, CheckInputs, CheckSummary, CheckedFile, Comparison,
    DefaultBranch, Happened, KeyFrom, KeyPatternUsed, LineCheck, LineGap, MisnamedRecord,
    NotByLine, PlanEntry, PlanOutcome, PlanPart, PlanPlace, PlanRename, TicketKeyInput,
    TicketState, Unplanned, Unsure, UnsureReason, check_inputs,
};
use claims::Claims;
pub use diff::{
    AnnotationDiff, AnnotationField, BoxChanges, ChangeCounts, ChangedField, DeclaredChange,
    DeclaredCounts, DeclaredGap, Diff, DiffSummary, FileCounts, FileDiff, FileGap, FileProblem,
    FileStatus, FlowDiff, FlowField, MAX_DIFF_BYTES, MAX_DIFF_READ_BYTES, NodeChange, NodeDiff,
    NodeSide, NotComparable, ParentDiff, ParentRef, RenameLink, StepChange, StepCounts, StepDiff,
    StepSide, SystemDiff, SystemField, SystemRef,
};
use meaning::Meaning;
pub use tree::MAX_TREE_BYTES;
use tree::Tree;
pub use validate::{
    BrokenStep, Doubt, DoubtReason, FileError, MAX_FINDINGS, MAX_UNREAD_SOURCES,
    MAX_VALIDATION_BYTES, MAX_VALIDATION_READ_BYTES, MissingNode, OrphanedAnnotation, RenamedTo,
    Renames, UnreadSource, Validation, ValidationSummary,
};

/// The id of the box for code no container claims.
pub const UNASSIGNED: &str = "unassigned";

/// The most container boxes on Level 1 (decision log 29).
pub const MAX_BOXES: usize = 30;

/// The most items returned from a list that comes from committed files.
pub const MAX_ITEMS: usize = 500;

/// The most boxes on one page of [`Query::more`] (decision log O6).
pub const PAGE_BOXES: usize = 100;

/// The most bytes one screen's boxes may take while they are worked out (see Screens).
pub const MAX_SCREEN_BYTES: usize = 64 << 20;

/// The most problems returned.
pub const MAX_PROBLEMS: usize = 100;

/// The longest JSON Pointer, field or message in a [`FileError`], in bytes; past it the text is cut
/// and ends in an ellipsis.
pub const MAX_ERROR_TEXT: usize = 4 << 10;

/// The most tickets named on one flow step end.
pub const MAX_PLANNED_BY: usize = 16;

/// The most `paths` patterns that count, across all containers.
pub const MAX_PATTERNS: usize = 256;

/// The longest `paths` pattern that counts, in bytes.
pub const MAX_PATTERN_BYTES: usize = 1024;

/// The longest container id that claims code, in bytes. Every flow end, planned node and search
/// hit in a container carries its id, so a longer one claims nothing.
pub const MAX_CONTAINER_ID_BYTES: usize = 256;

/// The most meaning files read for one snapshot.
pub const MAX_MEANING_FILES: usize = 5_000;

/// The most meaning text read for one snapshot, in bytes; the last file read may go past it.
pub const MAX_MEANING_BYTES: usize = 16 << 20;

/// How many times a call starts again when its list is replaced under it.
const ATTEMPTS: usize = 3;

/// Which index generation and list an answer comes from, and which `system.json` its
/// containers were read from. Sent back to [`Query::more`], which answers
/// [`QueryError::Stale`] when it no longer describes the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Snapshot {
    /// The index generation. A version means something only within one generation.
    pub generation: u64,
    /// The list's name, such as `refs/heads/main`.
    pub list: String,
    /// The list's version.
    pub version: i64,
    /// The commit the list was indexed from; `None` for the working tree.
    pub commit: Option<String>,
    /// A digest of the `system.json` the containers were read from (xxh3-64 of what was used,
    /// in hex): a working tree's file can change while its list stays the same.
    pub system_digest: String,
}

/// The snapshots a screen answers from: the list compared, and the base list when one was
/// given (decision log O4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Snapshots {
    /// The list asked about.
    pub compare: Snapshot,
    /// The base list, if one was given.
    pub base: Option<Snapshot>,
}

/// Which of the two lists a box is in, on a screen asked for with a base list. Without one,
/// every box is `compare`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Presence {
    /// In both lists.
    Both,
    /// Only in the list asked about.
    Compare,
    /// Only in the base list.
    Base,
}

/// A list cut at a bound: the first items, and how many there were.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
// Without a name of its own each use would be numbered (`Capped2`), by the order it is met in.
#[schemars(rename = "Capped-{T}")]
#[non_exhaustive]
pub struct Capped<T> {
    /// The first items, at most the bound.
    pub items: Vec<T>,
    /// How many there were in all.
    pub total: u64,
}

impl<T> Default for Capped<T> {
    fn default() -> Self {
        Capped {
            items: Vec::new(),
            total: 0,
        }
    }
}

impl<T> Capped<T> {
    fn new() -> Self {
        Self::default()
    }

    /// The first `bound` of `all`, and how many there were.
    pub fn of(all: impl IntoIterator<Item = T>, bound: usize) -> Self {
        let mut out = Capped::new();
        for item in all {
            out.push(item, bound);
        }
        out
    }

    /// Counts one more item and puts it first, so the bound never hides it.
    fn push_first(&mut self, item: T, bound: usize) {
        self.total += 1;
        self.items.insert(0, item);
        self.items.truncate(bound);
    }

    fn push(&mut self, item: T, bound: usize) {
        self.push_with(bound, || item);
    }

    /// Counts one more item, and makes it only if it is kept.
    fn push_with(&mut self, bound: usize, item: impl FnOnce() -> T) {
        self.total += 1;
        if self.items.len() < bound {
            self.items.push(item());
        }
    }
}

/// Something in the meaning layer that could not be used as written. The query still answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[non_exhaustive]
pub enum Problem {
    /// A meaning file that could not be read or parsed, or a ticket record whose id is not its
    /// file name. Its content is left out.
    File {
        /// The file, repository-relative.
        path: String,
        /// What was wrong.
        message: String,
    },
    /// A container pattern that cannot be read (the container claims nothing), or one that
    /// names a single path.
    Glob {
        /// The container's id.
        container: String,
        /// The pattern as written.
        pattern: String,
        /// What was wrong, and how to write it.
        message: String,
    },
    /// A container whose id is longer than [`MAX_CONTAINER_ID_BYTES`]. It claims nothing.
    LongContainerId {
        /// The first 100 characters of the id.
        container: String,
        /// The longest id that claims code, in bytes.
        limit: u64,
    },
    /// A container whose id is [`UNASSIGNED`], the id of the box for code no container claims.
    /// It claims nothing and has no box, and its patterns are not read.
    ReservedContainerId {
        /// The id.
        container: String,
    },
    /// A container whose id an earlier container in `system.json` already has. It claims
    /// nothing and has no box, and its patterns are not read; the first keeps its claims.
    DuplicateContainer {
        /// The first 100 characters of the id.
        container: String,
    },
    /// More patterns than [`MAX_PATTERNS`]; the rest were left out.
    TooManyPatterns {
        /// The most that count.
        limit: u64,
        /// How many were left out.
        ignored: u64,
    },
    /// More meaning files, or more meaning text, than one snapshot reads
    /// ([`MAX_MEANING_FILES`], [`MAX_MEANING_BYTES`]); the rest were left out, last in reading
    /// order (`system.json`, flow files, module files, ticket records). Listed first, so the cap
    /// on problems never hides it.
    TooManyFiles {
        /// The most files read.
        limit_files: u64,
        /// The most bytes read.
        limit_bytes: u64,
        /// How many files were left out.
        ignored: u64,
    },
    /// A file that a later container claims too. It stays with the first.
    ClaimedTwice {
        /// The file, repository-relative.
        path: String,
        /// The container it belongs to.
        container: String,
        /// The later container that claims it too.
        also: String,
    },
    /// Two module files annotate the same node. The first, in path order, is used.
    DuplicateAnnotation {
        /// The node id.
        id: String,
        /// The module file used.
        kept: String,
        /// The module file left out.
        ignored: String,
    },
    /// Two flows share an id. Flow files under `.arch/flows/` come first, then module files,
    /// each in path order; the first is used.
    DuplicateFlow {
        /// The flow id.
        id: String,
        /// The file of the flow used.
        kept: String,
        /// The file of the flow left out.
        ignored: String,
    },
    /// The working tree's files may differ from a commit's with nobody having edited them, so a
    /// diff with it can call unchanged files modified or removed. On a [`Diff`], on the answer of
    /// [`Query::level1_with_changes`], and, for a sparse checkout in which something is missing, on
    /// a [`Validation`].
    WorktreeNotAsCommitted {
        /// Git changes file content on checkout (line endings, LFS and the like), so files can
        /// read as modified.
        filters: bool,
        /// Some tracked files are left out of the working tree (a sparse checkout), so they
        /// read as removed.
        sparse: bool,
    },
    /// What changed could not be worked out, so no box has its counts: the diff is past a limit,
    /// or git could not read it. On the answer of [`Query::level1_with_changes`] only.
    ChangesNotCounted {
        /// Why, as [`Query::diff`] would say it.
        message: String,
    },
}

impl Problem {
    /// The text it holds, in bytes.
    fn bytes(&self) -> usize {
        let text: &[&String] = match self {
            Problem::File { path, message } => &[path, message],
            Problem::Glob {
                container,
                pattern,
                message,
            } => &[container, pattern, message],
            Problem::LongContainerId { container, .. }
            | Problem::ReservedContainerId { container }
            | Problem::DuplicateContainer { container } => &[container],
            Problem::ClaimedTwice {
                path,
                container,
                also,
            } => &[path, container, also],
            Problem::DuplicateAnnotation { id, kept, ignored }
            | Problem::DuplicateFlow { id, kept, ignored } => &[id, kept, ignored],
            Problem::ChangesNotCounted { message } => &[message],
            Problem::TooManyPatterns { .. }
            | Problem::TooManyFiles { .. }
            | Problem::WorktreeNotAsCommitted { .. } => &[],
        };
        text.iter().map(|t| t.len()).sum()
    }
}

/// One container on Level 1, or the Unassigned box.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ContainerBox {
    /// The container's id, or [`UNASSIGNED`].
    pub id: String,
    /// Its label.
    pub label: String,
    /// What it is, as `system.json` says.
    pub kind: Option<String>,
    /// Whether this is the box for code no container claims.
    pub unassigned: bool,
    /// Files it claims.
    pub files: u64,
    /// Types in those files.
    pub types: u64,
    /// Callables in those files.
    pub callables: u64,
    /// Which list it is in.
    pub presence: Presence,
    /// What changed in it, all zero when nothing did. Left out of the JSON when it was not
    /// worked out: only [`Query::level1_with_changes`] does that.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changes: Option<BoxChanges>,
}

/// The boxes folded past the cap, with their totals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct More {
    /// How many boxes folded.
    pub boxes: u64,
    /// Their files (on a group or type screen: the files of folded groups, and one for each
    /// folded file box).
    pub files: u64,
    /// Their types.
    pub types: u64,
    /// Their callables.
    pub callables: u64,
    /// What changed in them, added up; as for [`ContainerBox::changes`]. On Level 1 only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changes: Option<BoxChanges>,
}

/// Levels 0 and 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Level1 {
    /// Where the answer comes from.
    pub snapshots: Snapshots,
    /// Level 0: people and roles.
    pub actors: Capped<SystemEntry>,
    /// Level 0: third-party systems.
    pub external: Capped<SystemEntry>,
    /// Databases, caches, queues and the like.
    pub infra: Capped<Infra>,
    /// The relations `system.json` declares.
    pub edges: Capped<SystemEdge>,
    /// The container boxes in the one order (see the module docs), at most [`MAX_BOXES`]; the
    /// Unassigned box is always among them when it holds files.
    pub containers: Vec<ContainerBox>,
    /// What folded past the cap.
    pub more: Option<More>,
    /// How much changed in all, as [`Diff::summary`] says it; as for [`ContainerBox::changes`].
    /// It can say more than the boxes do: flows are in none, and a changed file that no
    /// container claims and that could not be indexed is on none when no other file is
    /// unclaimed, since there is no Unassigned box then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changes: Option<DiffSummary>,
    /// What could not be used as written.
    pub problems: Capped<Problem>,
}

/// What a flow step's end is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum EndStatus {
    /// Generated code in the list.
    Exists,
    /// An actor, external system, container or piece of infrastructure in `system.json`.
    System,
    /// Not there. A step to a node a ticket plans to add is still missing, and names the
    /// ticket in [`StepEnd::planned_by`] (decision log 29).
    Missing,
}

/// Where an entry of a ticket's plan (a node or a flow) stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PlanStatus {
    /// It is there.
    Exists,
    /// In the plan's `add` list and not there yet.
    Planned,
    /// In the `modify` or `remove` list and not there.
    Missing,
}

/// One end of a flow step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct StepEnd {
    /// The node id.
    pub id: String,
    /// What it is.
    pub status: EndStatus,
    /// For generated code, the first in path order of the paths looked up for it (see the
    /// module's Bounds): for a node in more than 16 stored files, which paths those are depends
    /// on the order the files were stored in.
    pub path: Option<String>,
    /// The container of that path; `None` when no container claims it.
    pub container: Option<String>,
    /// Other containers ([`UNASSIGNED`] for unclaimed code) where the same node is also held.
    pub also_in: Vec<String>,
    /// Tickets that plan to add it, sorted; at most [`MAX_PLANNED_BY`].
    pub planned_by: Capped<String>,
}

/// One step of a flow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct FlowStep {
    /// Where it starts.
    pub from: StepEnd,
    /// Where it goes.
    pub to: StepEnd,
    /// What passes between them.
    pub label: Option<String>,
}

/// One flow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct FlowSlice {
    /// Where the answer comes from.
    pub snapshot: Snapshot,
    /// The flow id.
    pub id: String,
    /// Which of the six flow types.
    pub flow_type: FlowType,
    /// Its label.
    pub label: Option<String>,
    /// The file that declares it.
    pub file: String,
    /// The steps in order, at most [`MAX_ITEMS`].
    pub steps: Capped<FlowStep>,
    /// The annotations of the step ends shown, by node id; a node with none is left out.
    pub annotations: BTreeMap<String, Annotation>,
    /// What could not be used as written.
    pub problems: Capped<Problem>,
}

/// Which list of a ticket's plan an entry is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Change {
    /// `add`.
    Add,
    /// `modify`.
    Modify,
    /// `remove`.
    Remove,
}

/// One node of a ticket's plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct PlannedNode {
    /// The node id.
    pub id: String,
    /// Which list it is in.
    pub change: Change,
    /// Exists, Planned (to add and not there) or Missing.
    pub status: PlanStatus,
    /// The first in path order of the paths looked up for it; as for [`StepEnd::path`], for a
    /// node in more than 16 stored files it depends on the order the files were stored in.
    pub path: Option<String>,
    /// The container of that path.
    pub container: Option<String>,
}

/// One flow of a ticket's plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct PlannedFlow {
    /// The flow id.
    pub id: String,
    /// Which list it is in.
    pub change: Change,
    /// Exists, Planned (to add and not there) or Missing, by the node rule.
    pub status: PlanStatus,
}

/// One ticket's nodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct TicketNodes {
    /// Where the answer comes from.
    pub snapshot: Snapshot,
    /// The ticket key.
    pub id: String,
    /// Its title.
    pub title: String,
    /// The tracker's status, as copied into the record.
    pub status: Option<String>,
    /// The plan's nodes: add, then modify, then remove, each as written; at most
    /// [`MAX_ITEMS`].
    pub nodes: Capped<PlannedNode>,
    /// The plan's flows, in the same order; at most [`MAX_ITEMS`].
    pub flows: Capped<PlannedFlow>,
    /// What could not be used as written.
    pub problems: Capped<Problem>,
}

/// A type or something that can be called.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum NodeKind {
    /// A class, interface, struct and the like.
    Type,
    /// A method, constructor or function.
    Callable,
}

/// One search hit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Hit {
    /// The node id.
    pub id: String,
    /// Its label.
    pub label: String,
    /// Type or callable.
    pub kind: NodeKind,
    /// The first path, in path order, that holds the stored file the hit was found in.
    pub path: String,
    /// The container of that path; `None` when no container claims it.
    pub container: Option<String>,
    /// Other containers ([`UNASSIGNED`] for unclaimed code) where the same node is also held.
    pub also_in: Vec<String>,
}

/// What a search found: at most 50 hits, sorted by id (decision log O9g).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SearchResults {
    /// Where the answer comes from.
    pub snapshot: Snapshot,
    /// The hits.
    pub hits: Vec<Hit>,
    /// The annotations of the hits, by node id; a node with none is left out.
    pub annotations: BTreeMap<String, Annotation>,
    /// What could not be used as written.
    pub problems: Capped<Problem>,
}

/// One step of a group screen's breadcrumbs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Crumb {
    /// The first crumb: the container's label. Each one after it: the screen's directory
    /// relative to the one before (the first of these from the repository root), so the group
    /// id of crumb `n` is the non-empty labels of crumbs 1 to `n` joined with `/`.
    pub label: String,
}

/// One box on a screen past Level 1, or a container box on a page of Level 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(
    tag = "box",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[non_exhaustive]
pub enum ScreenBox {
    /// A container, on a page of Level 1.
    Container(ContainerBox),
    /// A directory group, with every single-child chain below it folded into it.
    Group {
        /// Its directory, repository-relative: the deepest of the folded chain. Ask for its
        /// screen with [`Query::group`].
        id: String,
        /// The folded chain, relative to the screen it is on, such as `com/acme/articles`.
        label: String,
        /// Files under it.
        files: u64,
        /// Types in them.
        types: u64,
        /// Callables in them.
        callables: u64,
        /// What it is ordered by: types plus callables under it, the larger of the two lists'.
        size: u64,
        /// Which list it is in.
        presence: Presence,
    },
    /// A type, or on a type's screen any definition under it. Ask for what is under it with
    /// [`Query::members`].
    Node {
        /// The node id.
        id: String,
        /// Its label.
        label: String,
        /// Type or callable.
        kind: NodeKind,
        /// What the language pack calls it, such as `class` or `method`.
        pack_kind: String,
        /// The path it is shown at.
        path: String,
        /// What it is ordered by: itself and every definition under it, the larger of the two
        /// lists'.
        size: u64,
        /// Other containers ([`UNASSIGNED`] for unclaimed code) where the same node is also
        /// held, from up to 16 of its paths (see the module's Bounds).
        also_in: Vec<String>,
        /// Which list it is in.
        presence: Presence,
    },
    /// The functions declared at the top of one file, counted and not listed (KB "Grouping").
    File {
        /// The file, repository-relative.
        id: String,
        /// Its name.
        label: String,
        /// How many callables it declares outside any type.
        callables: u64,
        /// What it is ordered by: those callables and every definition under them, the larger
        /// of the two lists'.
        size: u64,
        /// Which list it is in.
        presence: Presence,
    },
}

/// One container's screen, or one directory group's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct GroupScreen {
    /// Where the answer comes from.
    pub snapshots: Snapshots,
    /// The container's id, or [`UNASSIGNED`].
    pub container: String,
    /// The group's directory, repository-relative (`""` for the repository root, and for a
    /// container that claims no files).
    pub id: String,
    /// The breadcrumbs: the container, then each screen from its top down to this one.
    pub crumbs: Vec<Crumb>,
    /// Child groups, types of the files directly in the directory, and one file box per file
    /// with top-level callables, in the one order; at most [`MAX_BOXES`].
    pub boxes: Vec<ScreenBox>,
    /// What folded past the cap; page through it with [`Query::more`].
    pub more: Option<More>,
    /// The annotations of the node boxes shown, by node id.
    pub annotations: BTreeMap<String, Annotation>,
    /// What could not be used as written.
    pub problems: Capped<Problem>,
}

/// One definition's screen: what is declared directly under it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct MembersScreen {
    /// Where the answer comes from.
    pub snapshots: Snapshots,
    /// The node id.
    pub id: String,
    /// Its label.
    pub label: String,
    /// Type or callable.
    pub kind: NodeKind,
    /// What the language pack calls it.
    pub pack_kind: String,
    /// The first in path order of the paths looked up for it (as for [`StepEnd::path`]); its
    /// members are read from the file there.
    pub path: String,
    /// The container of that path; `None` when no container claims it.
    pub container: Option<String>,
    /// Other containers ([`UNASSIGNED`] for unclaimed code) where the same node is also held.
    pub also_in: Vec<String>,
    /// Which list it is in.
    pub presence: Presence,
    /// Its nested types, local classes and callables, in the one order; at most
    /// [`MAX_BOXES`].
    pub boxes: Vec<ScreenBox>,
    /// What folded past the cap; page through it with [`Query::more`].
    pub more: Option<More>,
    /// The annotations of the definition and of the boxes shown, by node id.
    pub annotations: BTreeMap<String, Annotation>,
    /// What could not be used as written.
    pub problems: Capped<Problem>,
}

/// Which screen [`Query::more`] pages through.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "screen",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
#[non_exhaustive]
pub enum ScreenRef {
    /// Level 1's containers.
    Level1,
    /// A container's screen (`dir` absent) or a directory group's.
    Group {
        /// The container's id, or [`UNASSIGNED`].
        container: String,
        /// The group's id.
        dir: Option<String>,
    },
    /// A definition's screen.
    Members {
        /// The node id.
        id: String,
    },
}

/// Boxes that folded past a screen's cap, [`PAGE_BOXES`] at a time, in the screen's order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Page {
    /// Where the answer comes from: the snapshots it was asked at.
    pub snapshots: Snapshots,
    /// The screen.
    pub screen: ScreenRef,
    /// The position of the first box among the folded ones, from 0.
    pub offset: u64,
    /// How many boxes folded in all.
    pub total: u64,
    /// The boxes, at most [`PAGE_BOXES`].
    pub boxes: Vec<ScreenBox>,
    /// The annotations of the node boxes on the page, by node id.
    pub annotations: BTreeMap<String, Annotation>,
}

/// Why a query gave no answer.
#[derive(Debug)]
#[non_exhaustive]
pub enum QueryError {
    /// The source's list has not been indexed.
    NotIndexed {
        /// The list's name.
        list: String,
    },
    /// No flow has this id.
    NoSuchFlow {
        /// The id asked for, cut to 100 characters.
        id: String,
    },
    /// No ticket record has this key.
    NoSuchTicket {
        /// The key asked for, cut to 100 characters.
        key: String,
    },
    /// The container is not in `system.json` (nor is it [`UNASSIGNED`]), or the directory
    /// holds none of its files.
    NoSuchGroup {
        /// The container asked for, cut to 100 characters.
        container: String,
        /// The directory asked for, cut to 100 characters.
        dir: Option<String>,
    },
    /// No definition in the list has this id.
    NoSuchNode {
        /// The id asked for, cut to 100 characters.
        id: String,
    },
    /// One screen's boxes would take more than [`MAX_SCREEN_BYTES`] to work out, or its
    /// container's directory tree more than [`MAX_TREE_BYTES`]. A definition's screen is worked
    /// out again for each page, so each page of one past the budget is refused the same way.
    ScreenTooLarge {
        /// The budget that was passed, in bytes.
        limit: u64,
    },
    /// A diff would take more than [`MAX_DIFF_BYTES`], or read more than
    /// [`MAX_DIFF_READ_BYTES`] of stored files. Its lists are never cut short, so there is no
    /// answer: compare two lists that are closer together.
    DiffTooLarge {
        /// The budget that was passed, in bytes.
        limit: u64,
    },
    /// A snapshot sent to [`Query::more`] no longer describes its list: the list was indexed
    /// again, the index was replaced, or the `system.json` read for it changed. Ask for the
    /// screen again.
    Stale {
        /// The list that moved.
        list: String,
    },
    /// A list was replaced every time the call started; try again once indexing settles.
    Changing {
        /// The list that moved on the last attempt.
        list: String,
    },
    /// The index failed; see [`IndexError`] for what to do.
    Index(IndexError),
    /// Reading the meaning files from git failed.
    Git(crate::git_reader::Error),
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QueryError::NotIndexed { list } => write!(f, "{list} has not been indexed"),
            QueryError::NoSuchFlow { id } => write!(f, "no flow has the id {id:?}"),
            QueryError::NoSuchTicket { key } => write!(f, "no ticket record has the key {key:?}"),
            QueryError::NoSuchGroup {
                container,
                dir: None,
            } => write!(f, "no container has the id {container:?}"),
            QueryError::NoSuchGroup {
                container,
                dir: Some(dir),
            } => write!(f, "container {container:?} has no files in {dir:?}"),
            QueryError::NoSuchNode { id } => write!(f, "no definition has the id {id:?}"),
            QueryError::ScreenTooLarge { limit } => write!(
                f,
                "the screen would take more than {limit} bytes to work out"
            ),
            QueryError::DiffTooLarge { limit } => write!(
                f,
                "the diff would take more than {limit} bytes to work out; compare two lists that are closer \
                 together"
            ),
            QueryError::Stale { list } => {
                write!(
                    f,
                    "{list} changed since the screen was answered; ask for it again"
                )
            }
            QueryError::Changing { list } => write!(
                f,
                "{list} was replaced {ATTEMPTS} times during the query; try again"
            ),
            QueryError::Index(e) => write!(f, "{e}"),
            QueryError::Git(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for QueryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            QueryError::Index(e) => Some(e),
            QueryError::Git(e) => Some(e),
            _ => None,
        }
    }
}

impl From<IndexError> for QueryError {
    fn from(e: IndexError) -> Self {
        QueryError::Index(e)
    }
}

impl From<crate::git_reader::Error> for QueryError {
    fn from(e: crate::git_reader::Error) -> Self {
        QueryError::Git(e)
    }
}

/// What meaning is cached under: the commit it was read from, or, for a working tree, the
/// list's generation and version.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum MeaningKey {
    Commit(String),
    Worktree {
        list: String,
        generation: u64,
        version: i64,
    },
}

/// What claims are cached under.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ClaimsKey {
    generation: u64,
    list: String,
    version: i64,
    meaning: MeaningKey,
    /// A working tree's meaning can be read again under the same key after `system.json`
    /// changed on disk; claims, and trees built from them, follow the file they were worked out
    /// from.
    system_digest: String,
}

/// What a container's directory tree is cached under: the container and the claims of each
/// list it was built from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TreeKey {
    container: String,
    compare: ClaimsKey,
    base: Option<ClaimsKey>,
}

/// What the counts of one diff are cached under: both lists, and exactly the meaning they were
/// worked out from. A working tree's meaning can be read again under the same key after a file
/// changed on disk, so its key alone is not enough.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ChangesKey {
    compare: (ClaimsKey, u64),
    base: Option<(ClaimsKey, u64)>,
}

impl ChangesKey {
    fn of(pair: &Pair) -> Self {
        let key = |p: &Prepared| (p.claims_key(), p.meaning.digest);
        ChangesKey {
            compare: key(&pair.compare),
            base: pair.base.as_ref().map(key),
        }
    }
}

/// The most meaning snapshots and claims kept, and counts of diffs.
const CACHED: usize = 4;

/// The most directory trees kept.
const CACHED_TREES: usize = 16;

/// The most meaning text kept across cached snapshots, in bytes; the newest is kept whatever
/// its size.
const CACHED_MEANING_BYTES: usize = 16 << 20;

/// The most bytes kept across cached claims and directory trees (their paths, the meaning each
/// claims entry holds, and each group's ordered boxes once worked out), past what the call that
/// is running uses: that is kept whatever its size.
const CACHED_SCREEN_BYTES: usize = 64 << 20;

/// [`CACHED_SCREEN_BYTES`], or less in tests.
fn cached_screen_bytes() -> usize {
    #[cfg(test)]
    if let Some(bytes) = tests::CACHE_BYTES.with(std::cell::Cell::get) {
        return bytes;
    }
    CACHED_SCREEN_BYTES
}

/// Meaning, claims and directory trees kept between calls, for one repository. Keep one for
/// as long as the index is open; it holds at most four snapshots of meaning and of claims,
/// sixteen trees, the change counts of four diffs, and about 64 MiB of all but the meaning
/// together, plus everything the last call used, whatever its size.
#[derive(Debug, Default)]
pub struct QueryCache {
    meaning: Vec<(MeaningKey, Arc<Meaning>)>,
    claims: Vec<(ClaimsKey, Arc<Claims>, u64)>,
    trees: Vec<(TreeKey, Arc<Tree>, u64)>,
    /// The counts Level 1 shows, the most recently used last.
    changes: Vec<(ChangesKey, Arc<diff::level1::Kept>)>,
    /// Counts uses, so the least recently used claims or tree goes first.
    tick: u64,
    /// The first tick of the call that is running: nothing it used is dropped before it ends.
    /// `0` between calls.
    call_start: u64,
}

impl QueryCache {
    /// An empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Roughly how many bytes the cached claims, directory trees and change counts hold.
    pub fn bytes(&self) -> usize {
        self.claims.iter().map(|e| e.1.bytes).sum::<usize>()
            + self.trees.iter().map(|e| e.1.bytes()).sum::<usize>()
            + self
                .changes
                .iter()
                .map(|e| diff::level1::bytes(&e.1))
                .sum::<usize>()
    }

    /// Starts a call: what it uses is kept until [`QueryCache::end_call`].
    fn start_call(&mut self) {
        self.call_start = self.tick + 1;
    }

    /// Ends a call, and trims what is past the caps, keeping everything the call used (the
    /// next page of its screen finds it all), whatever its size.
    fn end_call(&mut self) {
        self.trim();
        self.call_start = 0;
    }

    fn meaning(&mut self, key: &MeaningKey) -> Option<Arc<Meaning>> {
        let at = self.meaning.iter().position(|(k, _)| k == key)?;
        let entry = self.meaning.remove(at);
        let found = Arc::clone(&entry.1);
        self.meaning.push(entry);
        Some(found)
    }

    fn keep_meaning(&mut self, key: MeaningKey, meaning: Arc<Meaning>) {
        self.meaning.retain(|(k, _)| *k != key);
        self.meaning.push((key, meaning));
        while self.meaning.len() > CACHED
            || (self.meaning.len() > 1
                && self.meaning.iter().map(|(_, m)| m.bytes).sum::<usize>() > CACHED_MEANING_BYTES)
        {
            self.meaning.remove(0);
        }
    }

    fn changes(&mut self, key: &ChangesKey) -> Option<Arc<diff::level1::Kept>> {
        let at = self.changes.iter().position(|(k, _)| k == key)?;
        let entry = self.changes.remove(at);
        let found = Arc::clone(&entry.1);
        self.changes.push(entry);
        Some(found)
    }

    fn keep_changes(&mut self, key: ChangesKey, changes: Arc<diff::level1::Kept>) {
        self.changes.retain(|(k, _)| *k != key);
        self.changes.push((key, changes));
        if self.changes.len() > CACHED {
            self.changes.remove(0);
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }

    fn claims(&mut self, key: &ClaimsKey) -> Option<Arc<Claims>> {
        let tick = self.next_tick();
        let entry = self.claims.iter_mut().find(|(k, _, _)| k == key)?;
        entry.2 = tick;
        Some(Arc::clone(&entry.1))
    }

    fn keep_claims(&mut self, key: ClaimsKey, claims: Arc<Claims>) {
        let tick = self.next_tick();
        self.claims.retain(|(k, _, _)| *k != key);
        self.claims.push((key, claims, tick));
        self.trim();
    }

    fn tree(&mut self, key: &TreeKey) -> Option<Arc<Tree>> {
        let tick = self.next_tick();
        let entry = self.trees.iter_mut().find(|(k, _, _)| k == key)?;
        entry.2 = tick;
        Some(Arc::clone(&entry.1))
    }

    fn keep_tree(&mut self, key: TreeKey, tree: Arc<Tree>) {
        let tick = self.next_tick();
        self.trees.retain(|(k, _, _)| *k != key);
        self.trees.push((key, tree, tick));
        self.trim();
    }

    /// Drops the least recently used claims and trees past their counts, then past
    /// [`CACHED_SCREEN_BYTES`] (a tree grows as its groups are ordered, so this runs at the end
    /// of every screen too). Never the most recently used, nor what the running call used.
    fn trim(&mut self) {
        let keep_from = if self.call_start == 0 {
            u64::MAX
        } else {
            self.call_start
        };
        fn oldest<K, V>(v: &[(K, V, u64)], keep_from: u64) -> Option<(usize, u64)> {
            v.iter()
                .enumerate()
                .filter(|(_, e)| e.2 < keep_from)
                .min_by_key(|(_, e)| e.2)
                .map(|(i, e)| (i, e.2))
        }
        while self.claims.len() > CACHED {
            let Some((i, _)) = oldest(&self.claims, keep_from) else {
                break;
            };
            self.claims.remove(i);
        }
        while self.trees.len() > CACHED_TREES {
            let Some((i, _)) = oldest(&self.trees, keep_from) else {
                break;
            };
            self.trees.remove(i);
        }
        loop {
            if self.bytes() <= cached_screen_bytes() || self.claims.len() + self.trees.len() <= 1 {
                break;
            }
            match (
                oldest(&self.claims, keep_from),
                oldest(&self.trees, keep_from),
            ) {
                (Some((i, a)), Some((_, b))) if a < b => {
                    self.claims.remove(i);
                }
                (_, Some((j, _))) => {
                    self.trees.remove(j);
                }
                (Some((i, _)), None) => {
                    self.claims.remove(i);
                }
                (None, None) => break,
            }
        }
    }
}

/// Queries over one repository's index and meaning. Make one per request; keep the
/// [`QueryCache`] between them.
pub struct Query<'a> {
    index: &'a mut Index,
    handle: &'a ReaderHandle,
    cache: &'a mut QueryCache,
}

impl fmt::Debug for Query<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Query").field("index", &self.index).finish()
    }
}

/// What a call reads under: the list, its state and the meaning that goes with it.
struct Prepared {
    list: String,
    generation: u64,
    state: crate::index::lists::ListState,
    meaning_key: MeaningKey,
    meaning: Arc<Meaning>,
}

/// What list `list` was indexed from: the commit `commit`, or the working tree.
fn source_of(list: &str, commit: Option<&str>) -> Result<Source, QueryError> {
    let Some(hex) = commit else {
        return Ok(Source::Worktree);
    };
    hex.parse().map(Source::Commit).map_err(|_| {
        QueryError::Index(IndexError::Damaged {
            message: format!("list {list:?} names a commit that is not one: {hex:?}"),
        })
    })
}

impl Prepared {
    /// What the list was indexed from: that commit, not what its ref leads to by now.
    fn source(&self) -> Result<Source, QueryError> {
        source_of(&self.list, self.state.commit.as_deref())
    }

    fn snapshot(&self) -> Snapshot {
        self.snapshot_with(&self.meaning)
    }

    /// The snapshot of an answer whose containers come from `meaning`.
    fn snapshot_with(&self, meaning: &Meaning) -> Snapshot {
        Snapshot {
            generation: self.generation,
            list: self.list.clone(),
            version: self.state.version,
            commit: self.state.commit.clone(),
            system_digest: meaning.system_digest.clone(),
        }
    }

    fn claims_key(&self) -> ClaimsKey {
        ClaimsKey {
            generation: self.generation,
            list: self.list.clone(),
            version: self.state.version,
            meaning: self.meaning_key.clone(),
            system_digest: self.meaning.system_digest.clone(),
        }
    }
}

/// A screen's lists: the one asked about, and the base list when one was given.
struct Pair {
    compare: Prepared,
    base: Option<Prepared>,
}

impl<'a> Query<'a> {
    /// A query over `index`, reading meaning files through `handle` (the same repository).
    pub fn new(index: &'a mut Index, handle: &'a ReaderHandle, cache: &'a mut QueryCache) -> Self {
        Query {
            index,
            handle,
            cache,
        }
    }

    /// Levels 0 and 1 for `source` (see the [module docs](self)), with box sizes and folding
    /// from `source` and `base` together when a base list is given.
    pub fn level1(&mut self, source: &Source, base: Option<&Source>) -> Result<Level1, QueryError> {
        self.answer_pair(source, base, |q, pair| screens::level1(q, pair))
    }

    /// [`Query::level1`] with a base list, and with what changed between the two on each container
    /// box, on the folded ones together and in all. It costs a diff the first time, which
    /// [`Query::level1`] never does; the counts are then kept until a list or a meaning file it
    /// was read with changes. When the diff is refused, or git cannot read it, the answer has no
    /// counts and [`Problem::ChangesNotCounted`] says why. With the working tree on a side, the
    /// counts are those of the first call for its list: a file put back or deleted on disk since then,
    /// which [`Query::diff`] looks for each time, changes them once the working tree is indexed again.
    /// Its problems are those of the side asked about: [`Diff::base_problems`] has the base side's.
    pub fn level1_with_changes(
        &mut self,
        source: &Source,
        base: &Source,
    ) -> Result<Level1, QueryError> {
        self.answer_pair(source, Some(base), diff::level1::level1)
    }

    /// The screen of container `container` ([`UNASSIGNED`] for code no container claims):
    /// its top when `dir` is `None`, else the directory group `dir` (a group id from a
    /// [`ScreenBox::Group`]). See the module docs.
    pub fn group(
        &mut self,
        source: &Source,
        container: &str,
        dir: Option<&str>,
        base: Option<&Source>,
    ) -> Result<GroupScreen, QueryError> {
        self.answer_pair(source, base, |q, pair| {
            screens::group(q, pair, container, dir)
        })
    }

    /// The screen of the definition with id `id`: what is declared directly under it, read
    /// from the file at its first path.
    pub fn members(
        &mut self,
        source: &Source,
        id: &str,
        base: Option<&Source>,
    ) -> Result<MembersScreen, QueryError> {
        self.answer_pair(source, base, |q, pair| screens::members(q, pair, id))
    }

    /// The boxes of `screen` that folded past its cap, from position `offset` among them, at
    /// most [`PAGE_BOXES`]. `at` is the screen's [`Snapshots`]; when either list no longer
    /// matches it, the answer is [`QueryError::Stale`]. `source` and `base` are the ones the
    /// screen was asked with.
    pub fn more(
        &mut self,
        source: &Source,
        base: Option<&Source>,
        at: &Snapshots,
        screen: &ScreenRef,
        offset: u64,
    ) -> Result<Page, QueryError> {
        self.answer_pair(source, base, |q, pair| {
            screens::more(q, pair, at, screen, offset)
        })
    }

    /// What differs between `base` and `source`: files, definitions, and everything around
    /// them. Both lists must be indexed. See the module docs, Diffs.
    pub fn diff(&mut self, source: &Source, base: &Source) -> Result<Diff, QueryError> {
        self.answer_pair(source, Some(base), diff::diff)
    }

    /// What in the `.arch` files at `source` does not hold: files that cannot be used, flow steps
    /// and annotations whose node is not there. With a `base` list, the new ids of definitions
    /// renamed since; it costs a diff when anything is missing. See the module docs, Validation.
    pub fn validate(
        &mut self,
        source: &Source,
        base: Option<&Source>,
    ) -> Result<Validation, QueryError> {
        self.answer_pair(source, base, validate::validate)
    }

    /// The plan of a ticket held against what changed at `source` since the base, with what
    /// [`Query::validate`] says of the two. `inputs` is what [`check_inputs`] made for the same
    /// source: when it found a base, index that commit as [`Source::Commit`] first, and `source`
    /// again. See the module docs, Checks.
    ///
    /// It compares lines on the calling thread, which needs the stack that
    /// [`ReaderHandle::changed_lines`] asks for: at least 1 MiB in a release build.
    pub fn check(&mut self, source: &Source, inputs: &CheckInputs) -> Result<Check, QueryError> {
        let base = match &inputs.base {
            BaseCommit::Found { commit } => Some(Source::Commit(commit.parse()?)),
            BaseCommit::Missing { .. } => None,
        };
        self.answer_pair(source, base.as_ref(), |q, pair| {
            check::check(q, pair, inputs)
        })
    }

    /// The flow with id `id` at `source`.
    pub fn flow(&mut self, source: &Source, id: &str) -> Result<FlowSlice, QueryError> {
        self.answer(source, |q, p| views::flow(q, p, id))
    }

    /// The nodes and flows of the ticket record with key `key` at `source`.
    pub fn ticket(&mut self, source: &Source, key: &str) -> Result<TicketNodes, QueryError> {
        self.answer(source, |q, p| views::ticket(q, p, key))
    }

    /// Text search in `source`'s list, as [`Index::search`] does it, with containers and
    /// annotations.
    pub fn search(&mut self, source: &Source, text: &str) -> Result<SearchResults, QueryError> {
        self.answer(source, |q, p| views::search(q, p, text))
    }

    /// Prepares the list and its meaning, then runs `view`, starting again when the list was
    /// replaced in between (`view` returns `None`).
    fn answer<T>(
        &mut self,
        source: &Source,
        view: impl Fn(&mut Self, &Prepared) -> Result<Option<T>, QueryError>,
    ) -> Result<T, QueryError> {
        let list = list_name(self.handle, source)?;
        for _ in 0..ATTEMPTS {
            let prepared = self.prepare(&list)?;
            if let Some(out) = view(self, &prepared)?
                && self.index.generation() == prepared.generation
            {
                return Ok(out);
            }
        }
        Err(QueryError::Changing { list })
    }

    /// As [`Query::answer`], for a list and an optional base list, both prepared on every
    /// attempt and read in one transaction by `view`.
    fn answer_pair<T>(
        &mut self,
        source: &Source,
        base: Option<&Source>,
        view: impl Fn(&mut Self, &Pair) -> Result<Option<T>, QueryError>,
    ) -> Result<T, QueryError> {
        let list = list_name(self.handle, source)?;
        let base_list = base.map(|b| list_name(self.handle, b)).transpose()?;
        let mut moved = list.clone();
        for _ in 0..ATTEMPTS {
            let compare = self.prepare(&list)?;
            let base = match &base_list {
                Some(name) => Some(self.prepare(name)?),
                None => None,
            };
            if let Some(b) = &base
                && b.generation != compare.generation
            {
                // The index was replaced between the two.
                moved = list.clone();
                continue;
            }
            let pair = Pair { compare, base };
            self.cache.start_call();
            let out = view(self, &pair);
            self.cache.end_call();
            if let Some(out) = out?
                && self.index.generation() == pair.compare.generation
            {
                return Ok(out);
            }
            moved = self.moved(&pair)?;
        }
        Err(QueryError::Changing { list: moved })
    }

    /// Which of `pair`'s lists is no longer in the state it was prepared for: the base list
    /// when only it moved, else the list asked about.
    fn moved(&mut self, pair: &Pair) -> Result<String, QueryError> {
        let Some(base) = &pair.base else {
            return Ok(pair.compare.list.clone());
        };
        let now = self.index.read(|conn, _| {
            Ok((
                crate::index::lists::state(conn, &pair.compare.list)?,
                crate::index::lists::state(conn, &base.list)?,
            ))
        })?;
        let compare_same = now.0.as_ref() == Some(&pair.compare.state)
            && self.index.generation() == pair.compare.generation;
        Ok(if compare_same && now.1.as_ref() != Some(&base.state) {
            base.list.clone()
        } else {
            pair.compare.list.clone()
        })
    }

    fn prepare(&mut self, list: &str) -> Result<Prepared, QueryError> {
        let state = self
            .index
            .read(|conn, _| crate::index::lists::state(conn, list))?
            .ok_or_else(|| QueryError::NotIndexed {
                list: list.to_owned(),
            })?;
        let generation = self.index.generation();
        let source = source_of(list, state.commit.as_deref())?;
        let meaning_key = match &state.commit {
            Some(hex) => MeaningKey::Commit(hex.clone()),
            None => MeaningKey::Worktree {
                list: list.to_owned(),
                generation,
                version: state.version,
            },
        };
        let meaning = match self.cache.meaning(&meaning_key) {
            Some(m) => m,
            None => {
                let m = Arc::new(Meaning::load(self.handle, &source)?);
                self.cache.keep_meaning(meaning_key.clone(), Arc::clone(&m));
                m
            }
        };
        Ok(Prepared {
            list: list.to_owned(),
            generation,
            state,
            meaning_key,
            meaning,
        })
    }
}

/// The first 100 characters of `text`, for an error that echoes what a caller sent.
fn cut(text: &str) -> String {
    text.chars().take(100).collect()
}

/// The container ids (or [`UNASSIGNED`]) of `paths` other than the first's, each once, in
/// path order.
fn also_in(meaning: &Meaning, paths: &[String]) -> Vec<String> {
    let first = paths.first().map(|p| meaning.container_of(p));
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for path in paths.iter().skip(1) {
        let container = meaning.container_of(path);
        if Some(container) == first {
            continue;
        }
        let id = container.unwrap_or(UNASSIGNED).to_owned();
        if seen.insert(id.clone()) {
            out.push(id);
        }
    }
    out
}

#[cfg(test)]
mod tests;
