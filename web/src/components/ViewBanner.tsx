// The banner an operator sees while they are acting as somebody else's organisation.
//
// It is not decoration. A session inside an organisation looks exactly like that organisation's own app,
// so without this an operator could change the wrong organisation's settings believing they were in the
// console. It names whose organisation this is, counts down the time-box, and offers the way out, and it
// is on every page because the way out has to be.

import { useEffect, useState } from "react";
import type { ViewInfo } from "../api/types";
import { minutesLeft } from "../view";
import { Icon } from "./Icon";

/** How often the countdown is redrawn. A minute is the unit shown, so half of one keeps it honest. */
const TICK_MS = 30_000;

export function ViewBanner({ viewing, organisation, onLeave }: { viewing: ViewInfo; organisation: string; onLeave: () => void }) {
  const [now, setNow] = useState(() => new Date());
  useEffect(() => {
    const timer = window.setInterval(() => setNow(new Date()), TICK_MS);
    return () => window.clearInterval(timer);
  }, []);

  const minutes = minutesLeft(viewing.expires_at, now);
  const left = minutes >= 1 ? `${minutes} min left` : "ending now";
  return (
    <div className="view-banner" role="status">
      <Icon name="shield" size={16} strokeWidth={1.6} />
      <span className="view-banner-text">
        You are acting as <b>{organisation}</b> as the operator {viewing.operator}.
      </span>
      <span className="view-banner-left mono">{left}</span>
      <button className="btn" type="button" onClick={onLeave}>
        Leave
      </button>
    </div>
  );
}
