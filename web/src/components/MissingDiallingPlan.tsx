// The organisation's console says, on every page, when the organisation has no dialling plan: it was created
// before one was required, and until it has one a divert or a call out to a full number fails.

import { useEffect, useState } from "react";
import { api } from "../api/client";
import type { NumberPlan } from "../api/types";
import { warnsOfMissingPlan } from "../dialling";
import { Link } from "../router";
import { Icon } from "./Icon";

/** `reads`: whether this user may read the organisation's dialling plan, which is the settings section's. */
export function MissingDiallingPlan({ reads, path }: { reads: boolean; path: string }) {
  // Undefined until read. Read again on each page, so saving a plan on the settings page clears it.
  const [plan, setPlan] = useState<NumberPlan | null | undefined>(undefined);
  useEffect(() => {
    if (!reads) return;
    let active = true;
    api.organisation.diallingPlan().then(
      (state) => {
        if (active) setPlan(state.plan);
      },
      // Saying nothing is right here: the page itself shows whatever went wrong.
      () => undefined,
    );
    return () => {
      active = false;
    };
  }, [reads, path]);
  if (!warnsOfMissingPlan(reads, path, plan)) return null;
  return (
    <div className="notice warn" role="status" style={{ margin: "12px 22px 0" }}>
      <Icon name="warning" />
      <span>
        This organisation has no dialling plan, so a flow cannot tell a number at home from one abroad and a divert or
        a call out to a full number fails. <Link to="/settings">Set it under Settings</Link>.
      </span>
    </div>
  );
}
