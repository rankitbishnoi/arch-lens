// Compile-time guard for the cue tables in ./shade: no two diff statuses share a glyph (on edges
// it is the only cue besides colour), no two overlays share a channel except `planned` and
// `missing`, which never apply together and differ in cue, and no overlay draws on the diff badge. Exhaustiveness comes from `satisfies Record<…>` in ./shade. Checked by
// `tsc --noEmit`; nothing imports this file, so it is not bundled.

import type { DIFF_CUES, DiffStatus, OVERLAY_CUES, Overlay } from "./shade";

type Equal<A, B> =
  (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : false;
type Expect<T extends true> = T;

type GlyphCollisions = {
  [A in DiffStatus]: {
    [B in Exclude<DiffStatus, A>]: (typeof DIFF_CUES)[A]["glyph"] extends (typeof DIFF_CUES)[B]["glyph"]
      ? [A, B]
      : never;
  }[Exclude<DiffStatus, A>];
}[DiffStatus];

type OverlayKey<O extends Overlay> =
  `${(typeof OVERLAY_CUES)[O]["channel"]}|${(typeof OVERLAY_CUES)[O]["cue"]}`;

type OverlayCollisions = {
  [A in Overlay]: {
    [B in Exclude<Overlay, A>]: OverlayKey<A> extends OverlayKey<B> ? [A, B] : never;
  }[Exclude<Overlay, A>];
}[Overlay];

type ChannelCollisions = {
  [A in Overlay]: {
    [B in Exclude<Overlay, A>]: (typeof OVERLAY_CUES)[A]["channel"] extends (typeof OVERLAY_CUES)[B]["channel"]
      ? [A, B]
      : never;
  }[Exclude<Overlay, A>];
}[Overlay];

type OverlaysOnTheBadge = {
  [O in Overlay]: (typeof OVERLAY_CUES)[O]["channel"] extends "badge" ? O : never;
}[Overlay];

export type NoTwoStatusesShareAGlyph = Expect<Equal<GlyphCollisions, never>>;
export type NoTwoOverlaysShareACue = Expect<Equal<OverlayCollisions, never>>;
export type OnlyPlannedAndMissingShareAChannel = Expect<
  Equal<ChannelCollisions, ["planned", "missing"] | ["missing", "planned"]>
>;
export type NoOverlayDrawsOnTheBadge = Expect<Equal<OverlaysOnTheBadge, never>>;
