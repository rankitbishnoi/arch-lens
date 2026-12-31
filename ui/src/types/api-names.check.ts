// Compile-time guard for the generated types in ./api, used here the way the app uses them: answers
// are told apart by their fields, a field that can be empty is `null` and never left out, and a
// misspelt field is an error. Checked by `tsc --noEmit`; nothing imports this file, so it is not
// bundled.

import type * as Api from "./api";
import type {
  ArchLensAPIAnswer,
  CappedGitRef,
  ErrorAnswer,
  ErrorCode,
  GroupScreen,
  Level1,
  ListState,
  RefList,
  Snapshots,
  Status,
} from "./api";

type Equal<A, B> =
  (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : false;
type Expect<T extends true> = T;

export type CodeMatchesErrorCode = Expect<Equal<ErrorAnswer["error"]["code"], ErrorCode>>;
export type TagsMatchLocalBranches = Expect<Equal<RefList["tags"], RefList["local"]>>;
export type LocalIsCapped = Expect<Equal<RefList["local"], CappedGitRef>>;
export type BaseIsNullWhenEmpty = Expect<Equal<undefined extends Snapshots["base"] ? 1 : 0, 0>>;
export type ChangesCanBeLeftOut = Expect<Equal<undefined extends Level1["changes"] ? 1 : 0, 1>>;
export type ScreensAreAnswers = Expect<Equal<Extract<ArchLensAPIAnswer, GroupScreen>, GroupScreen>>;
// @ts-expect-error -- a list is named by what is in it; a number would change with the order.
export type NoNumberedList = Api.Capped2;

export function headCommit(refs: RefList): string | null {
  return refs.head.kind === "unborn" ? null : refs.head.commit;
}

export function progress(state: ListState): number | null {
  return state.kind === "indexing" && state.total !== null ? state.done / state.total : null;
}

export function changed(before: Status, now: Status): boolean {
  // @ts-expect-error -- there is no such field.
  void now.worktree.version;
  return before.session !== now.session || before.worktree.revision !== now.worktree.revision;
}
