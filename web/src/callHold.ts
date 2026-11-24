// A call's legal hold, as the Calls page offers it: who holds it and what the viewer may do about it. The API
// is the boundary (an organisation's release of the operator's hold is a 409, and an operator acting as the
// organisation may not release anything); this only keeps a button from being offered that can only fail.

import type { CallHolder } from "./api/types";
import { whyUnavailable } from "./view";

export interface HoldControl {
  /** The words on the call's badge, or null for a call nobody holds. */
  badge: string | null;
  /** The one button to offer, or null for none. */
  action: "hold" | "release" | null;
  /** Why there is no button, or what the hold means, when that needs saying. */
  note: string | null;
}

/**
 * What to show for a call held by `holder` (null: not held). A member sees the badge and no control, since
 * holding is the Calls section's. An operator acting as the organisation may not release a hold, and is
 * not offered one to place either, since they would then be unable to lift it from there.
 */
export function holdControl(holder: CallHolder | null, who: { member: boolean; viewing: boolean }): HoldControl {
  const badge = holder === "operator" ? "held by the operator" : holder === "organisation" ? "legal hold" : null;
  if (who.member) return { badge, action: null, note: null };
  if (who.viewing) {
    return { badge, action: null, note: holder === null ? null : whyUnavailable("destructive") };
  }
  switch (holder) {
    case null:
      return { badge, action: "hold", note: null };
    case "organisation":
      return { badge, action: "release", note: null };
    case "operator":
      return {
        badge,
        action: null,
        note: "The operator placed this hold, and only the operator can lift it.",
      };
  }
}
