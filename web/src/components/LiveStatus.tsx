// The sidebar's live-call status: whether this siphon-pbx takes calls, and whether siphon-sip answers it.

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
          "No siphon-sip control plane is configured, so this siphon-pbx takes no calls. Everything here can still be built, published and simulated.",
        ]
      : live.connected
        ? [
            "var(--ok)",
            "live calls connected",
            "The call service is connected. Live flows support schedules, announcements, keypad menus, ringing extensions and voicemail. Live queue handling is not implemented in this PBX release, so a flow with a queue block in it cannot be published.",
          ]
        : [
            "var(--warn)",
            "siphon-sip not answering",
            "Live calls are configured, but siphon-sip's control plane is not answering.",
          ];

  return (
    <span className="row" style={{ gap: 7 }} title={title}>
      <span className="dot" style={{ background: colour }} />
      {label}
    </span>
  );
}
