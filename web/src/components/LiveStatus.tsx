// The sidebar's live-call status: whether this PBX takes calls, and whether call control answers it.
// An organisation's people see this, so it names no component: those names are the operator's.

import { useEffect, useState } from "react";
import { api } from "../api/client";
import type { LiveCalls } from "../api/types";

const REFRESH_MS = 30_000;

export function LiveStatus() {
  const [live, setLive] = useState<LiveCalls | null>(null);

  useEffect(() => {
    let active = true;
    const load = () => {
      api.system().then(
        (system) => {
          if (active) setLive(system.live_calls);
        },
        () => {
          if (active) setLive(null);
        },
      );
    };
    load();
    const timer = window.setInterval(load, REFRESH_MS);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, []);

  const [colour, label, title] =
    live === null
      ? ["var(--warn)", "live call status unknown", "The live call connection status is not available."]
      : !live.configured
      ? [
          "var(--warn)",
          "live calls off",
          "No call control is configured, so this PBX takes no calls. Everything here can still be built, published and simulated.",
        ]
      : live.connected
        ? [
            "var(--ok)",
            "live calls connected",
            "The call service is connected. Live flows support schedules, announcements, keypad menus, ringing extensions, queues and voicemail.",
          ]
        : [
            "var(--warn)",
            "call control not answering",
            "Live calls are configured, but call control is not answering.",
          ];

  return (
    <span className="row" style={{ gap: 7 }} title={title}>
      <span className="dot" style={{ background: colour }} />
      {label}
    </span>
  );
}
