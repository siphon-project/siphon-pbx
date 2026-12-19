// Line icons drawn on a 16-unit grid, stroked with the current colour.

import type { ReactNode } from "react";
import type { StatusBrand } from "../api/types";
import { brandAssetUrl, hasAsset, useBrand } from "../brand";

const phone = (
  <path d="M3.5 2.5h2.2l1.1 2.8-1.4 1a7.5 7.5 0 0 0 4.3 4.3l1-1.4 2.8 1.1v2.2a1 1 0 0 1-1 1A11 11 0 0 1 2.5 3.5a1 1 0 0 1 1-1z" />
);

const paths = {
  inbound: (
    <>
      {phone}
      <path d="M10.5 2v3.5H14" />
      <path d="M10.5 5.5 14.5 1.5" />
    </>
  ),
  clock: (
    <>
      <circle cx="8" cy="8" r="6" />
      <path d="M8 4.8V8l2.2 1.4" />
    </>
  ),
  toggle: (
    <>
      <rect x="1.5" y="4.5" width="13" height="7" rx="3.5" />
      <circle cx="11" cy="8" r="1.7" />
    </>
  ),
  braces: (
    <path d="M5.5 2.5C4.2 2.5 4 3.3 4 4.5v1.8C4 7.4 3.4 8 2.5 8c.9 0 1.5.6 1.5 1.7v1.8c0 1.2.2 2 1.5 2M10.5 2.5c1.3 0 1.5.8 1.5 2v1.8c0 1.1.6 1.7 1.5 1.7-.9 0-1.5.6-1.5 1.7v1.8c0 1.2-.2 2-1.5 2" />
  ),
  branch: (
    <>
      <circle cx="4" cy="3.5" r="1.6" />
      <circle cx="4" cy="12.5" r="1.6" />
      <circle cx="12" cy="5" r="1.6" />
      <path d="M4 5.1v5.8M12 6.6c0 3-3.5 3-6.8 4.8" />
    </>
  ),
  pulse: <path d="M1.5 8.5h3l2-5 3 9 2-4h3" />,
  speaker: (
    <>
      <path d="M2.5 6.2h2.4L8.5 3v10L4.9 9.8H2.5z" />
      <path d="M11 5.6a3.4 3.4 0 0 1 0 4.8" />
      <path d="M12.9 3.8a6 6 0 0 1 0 8.4" />
    </>
  ),
  bot: (
    <>
      <rect x="2.5" y="4.5" width="11" height="8" rx="2.5" />
      <circle cx="6" cy="8.5" r="1" fill="currentColor" stroke="none" />
      <circle cx="10" cy="8.5" r="1" fill="currentColor" stroke="none" />
      <path d="M8 2v2.5" />
    </>
  ),
  // A bot with ringing arcs beside it: the bot is being rung up, the caller is still ringing.
  prepare_bot: (
    <>
      <rect x="2" y="6.5" width="9" height="7" rx="2.5" />
      <circle cx="5.2" cy="10" r="0.9" fill="currentColor" stroke="none" />
      <circle cx="7.8" cy="10" r="0.9" fill="currentColor" stroke="none" />
      <path d="M6.5 4.2v2.3" />
      <path d="M11.6 3.9a2.8 2.8 0 0 1 1.9 1.9" />
      <path d="M10.7 1.6a5.2 5.2 0 0 1 3.7 3.7" />
    </>
  ),
  speech: (
    <>
      <path d="M13.5 9.3a2 2 0 0 1-2 2H6.2L2.5 13.8V4.7a2 2 0 0 1 2-2h7a2 2 0 0 1 2 2z" />
      <path d="M5.5 6.2h5M5.5 8.6h3" />
    </>
  ),
  keypad: (
    <g fill="currentColor" stroke="none">
      {[4, 8, 12].flatMap((y) =>
        [4, 8, 12].map((x) => <circle key={`${x}-${y}`} cx={x} cy={y} r="1.2" />),
      )}
    </g>
  ),
  phone,
  person: (
    <>
      <circle cx="8" cy="5.3" r="2.6" />
      <path d="M3 13.8c.4-2.7 2.4-4.2 5-4.2s4.6 1.5 5 4.2" />
    </>
  ),
  people: (
    <>
      <circle cx="6" cy="5.5" r="2.3" />
      <path d="M1.8 13.5c.3-2.3 2-3.6 4.2-3.6s3.9 1.3 4.2 3.6" />
      <circle cx="11.6" cy="6.2" r="1.8" />
      <path d="M11.4 9.8c1.7.1 2.8 1.3 3 3" />
    </>
  ),
  queue: (
    <>
      <path d="M5.5 4h8M5.5 8h8M5.5 12h8" />
      <path d="M2.5 4h.1M2.5 8h.1M2.5 12h.1" strokeWidth="2.2" />
    </>
  ),
  voicemail: (
    <>
      <circle cx="4.5" cy="8.5" r="2.5" />
      <circle cx="11.5" cy="8.5" r="2.5" />
      <path d="M4.5 11h7" />
    </>
  ),
  // The record mark every recorder has used since tape: a ring with its centre filled. Drawn as two
  // circles in the same single stroke style as the rest rather than as a solid disc, so it sits beside
  // the voicemail and transcript marks instead of shouting over them.
  record: (
    <>
      <circle cx="8" cy="8" r="6" />
      <circle cx="8" cy="8" r="2.5" fill="currentColor" />
    </>
  ),
  // Speech becoming text: three bars of a waveform on the left, three lines of writing on the right.
  transcript: (
    <>
      <path d="M2 6.5v3M4.5 4.5v7M7 6v4" />
      <path d="M10 5h4M10 8h4M10 11h2.5" />
    </>
  ),
  // Sound arriving at an ear: the ear's open curve, and two arcs of sound reaching it. Single stroke, like the
  // rest, so it sits beside the transcript and translate marks.
  listen: (
    <>
      <path d="M11 6.5a3.5 3.5 0 0 0-7 0c0 2.2 1.5 3 2.2 4 .6.9.3 2.5 1.8 2.5 1.2 0 1.7-1 1.7-2" />
      <path d="M1.5 4.5a6 6 0 0 1 2-2.4M1 8.5h0" />
    </>
  ),
  // Two speech marks, one answering the other: an arrow each way, offset, so it reads as a conversation
  // carried across rather than a swap.
  translate: (
    <>
      <path d="M2 5h10.5M10 2.5 12.5 5 10 7.5" />
      <path d="M14 11H3.5M6 8.5 3.5 11 6 13.5" />
    </>
  ),
  // A phone seen from the front: the app that calls without SIP.
  mobile: (
    <>
      <rect x="4.5" y="1.5" width="7" height="13" rx="1.8" />
      <path d="M7 12.2h2" />
    </>
  ),
  hangup: <g transform="rotate(135 8 8)">{phone}</g>,
  flows: (
    <>
      <rect x="1.5" y="2" width="5" height="4" rx="1.2" />
      <rect x="9.5" y="10" width="5" height="4" rx="1.2" />
      <path d="M6.5 4h2a2 2 0 0 1 2 2v4" />
    </>
  ),
  calendar: (
    <>
      <rect x="2.5" y="3.5" width="11" height="10" rx="1.5" />
      <path d="M2.5 6.8h11M5.5 2v3M10.5 2v3" />
    </>
  ),
  settings: (
    <>
      <path d="M2.5 5h11M2.5 11h11" />
      <circle cx="6" cy="5" r="1.8" fill="var(--surface)" />
      <circle cx="10.5" cy="11" r="1.8" fill="var(--surface)" />
    </>
  ),
  plus: <path d="M8 3v10M3 8h10" />,
  minus: <path d="M3 8h10" />,
  search: (
    <>
      <circle cx="7" cy="7" r="4.5" />
      <path d="M10.5 10.5 14 14" />
    </>
  ),
  back: <path d="M10 3.5 5.5 8l4.5 4.5" />,
  chevron: <path d="M6 3.5 10.5 8 6 12.5" />,
  undo: (
    <>
      <path d="M5.5 4 2.5 7l3 3" />
      <path d="M2.5 7h7a3.5 3.5 0 0 1 0 7H8" />
    </>
  ),
  redo: (
    <>
      <path d="M10.5 4l3 3-3 3" />
      <path d="M13.5 7h-7a3.5 3.5 0 0 0 0 7H8" />
    </>
  ),
  tidy: (
    <>
      <rect x="2" y="2" width="5" height="5" rx="1.2" />
      <rect x="9" y="9" width="5" height="5" rx="1.2" />
      <path d="M7 4.5h2.5a1.5 1.5 0 0 1 1.5 1.5V9" />
    </>
  ),
  fit: <path d="M2.5 6V2.5H6M10 2.5h3.5V6M13.5 10v3.5H10M6 13.5H2.5V10" />,
  qr: (
    <>
      <rect x="2" y="2" width="5" height="5" rx="1" />
      <rect x="9" y="2" width="5" height="5" rx="1" />
      <rect x="2" y="9" width="5" height="5" rx="1" />
      <path d="M9.5 9.5h1.5M13 9.5h1M9.5 13h1.5M13 12v2" />
    </>
  ),
  play: <path d="M4.5 2.8v10.4L13 8z" fill="currentColor" stroke="none" />,
  stop: <rect x="4" y="4" width="8" height="8" rx="1.5" fill="currentColor" stroke="none" />,
  check: <path d="M3 8.5 6.5 12 13 4.5" />,
  warning: (
    <>
      <path d="M8 2 14.5 13.5h-13z" />
      <path d="M8 6.5v3M8 11.6v.1" />
    </>
  ),
  close: <path d="M4 4l8 8M12 4l-8 8" />,
  reject: (
    <>
      <circle cx="8" cy="8" r="5.5" />
      <path d="M4.1 11.9 11.9 4.1" />
    </>
  ),
  outbound: (
    <>
      <path d="M2.5 13.5v-9a1 1 0 0 1 1-1H8" />
      <path d="M13.5 2.5 7.5 8.5M13.5 2.5H10M13.5 2.5V6" />
      <path d="M2.5 13.5h6" />
    </>
  ),
  destination: (
    <>
      <path d="M8 14.5S3 10.2 3 6.8a5 5 0 0 1 10 0c0 3.4-5 7.7-5 7.7z" />
      <circle cx="8" cy="6.8" r="1.8" />
    </>
  ),
  // A call that comes in level and is turned away somewhere else. The arrow head is the same corner
  // the outbound icon uses, so the two read as the same family of movement.
  divert: (
    <>
      <path d="M1.5 12.5h4.1c3.3 0 5.1-3.1 6.6-5.4" />
      <path d="M13.5 3.5H10M13.5 3.5V7" />
      <path d="M8.2 12.5h5.3" />
    </>
  ),
  trash: (
    <>
      <path d="M2.5 4.5h11M6 4.5V3h4v1.5" />
      <path d="M4 4.5l.7 9h6.6l.7-9" />
    </>
  ),
  upload: (
    <>
      <path d="M8 10.5V2.5M4.8 5.5 8 2.5l3.2 3" />
      <path d="M2.5 10.5v3h11v-3" />
    </>
  ),
  signout: (
    <>
      <path d="M6 2.5H3.5a1 1 0 0 0-1 1v9a1 1 0 0 0 1 1H6" />
      <path d="M6.5 8h7M10.5 4.8 13.5 8l-3 3.2" />
    </>
  ),
  key: (
    <>
      <circle cx="5" cy="11" r="2.8" />
      <path d="M7 9 13.5 2.5M11 5l1.8 1.8M9.3 6.7l1.3 1.3" />
    </>
  ),
  lock: (
    <>
      <rect x="3" y="7" width="10" height="7" rx="1.5" />
      <path d="M5.5 7V5a2.5 2.5 0 0 1 5 0v2" />
    </>
  ),
  shield: (
    <>
      <path d="M8 1.8 13 3.8v4.1c0 3-2.1 5.3-5 6.3-2.9-1-5-3.3-5-6.3V3.8z" />
      <path d="M5.8 8.1 7.4 9.7l3-3.2" />
    </>
  ),
  passkey: (
    <>
      <circle cx="6" cy="5" r="2.5" />
      <path d="M1.8 13.5c.3-2.4 2-3.8 4.2-3.8 1 0 1.9.3 2.6.8" />
      <circle cx="12" cy="9" r="1.8" />
      <path d="M12 10.8v3.7M12 12.8h1.4" />
    </>
  ),
  mail: (
    <>
      <rect x="1.5" y="3.5" width="13" height="9" rx="1.5" />
      <path d="M2 4.5 8 9l6-4.5" />
    </>
  ),
  server: (
    <>
      <rect x="2" y="2.5" width="12" height="4.5" rx="1.2" />
      <rect x="2" y="9" width="12" height="4.5" rx="1.2" />
      <path d="M4.5 4.75h.1M4.5 11.25h.1" strokeWidth="2" />
    </>
  ),
  palette: (
    <>
      <path d="M8 2.5a5.5 5.5 0 1 0 0 11c.9 0 1.3-.8.8-1.5-.5-.8 0-1.7.9-1.7h1.4a2.4 2.4 0 0 0 2.4-2.4C13.5 4.8 11 2.5 8 2.5z" />
      <path d="M5.2 7.3h.1M7.4 5.1h.1M10.2 5.6h.1" strokeWidth="2" />
    </>
  ),
  language: (
    <>
      <circle cx="8" cy="8" r="5.75" />
      <path d="M2.25 8h11.5M8 2.25c1.6 1.6 2.3 3.6 2.3 5.75S9.6 12.15 8 13.75M8 2.25C6.4 3.85 5.7 5.85 5.7 8s.7 4.15 2.3 5.75" />
    </>
  ),
  logo: <path d="M4 13V6.5C4 4.3 5.6 3 8 3s4 1.3 4 3.5V13" />,
  sun: (
    <>
      <circle cx="8" cy="8" r="2.8" />
      <path d="M8 1.5v1.6M8 12.9v1.6M1.5 8h1.6M12.9 8h1.6M3.4 3.4l1.1 1.1M11.5 11.5l1.1 1.1M3.4 12.6l1.1-1.1M11.5 4.5l1.1-1.1" />
    </>
  ),
  moon: <path d="M13 9.6A5.5 5.5 0 0 1 6.4 3 5.5 5.5 0 1 0 13 9.6z" />,
  monitor: (
    <>
      <rect x="1.5" y="2.5" width="13" height="8.5" rx="1.5" />
      <path d="M6 13.5h4M8 11v2.5" />
    </>
  ),
  help: (
    <>
      <circle cx="8" cy="8" r="6" />
      <path d="M6.3 6.2a1.8 1.8 0 0 1 3.5.5c0 1.2-1.8 1.5-1.8 2.6M8 11.4h.01" />
    </>
  ),
  book: (
    <>
      <path d="M2.5 3.5c1.8-.6 3.7-.4 5.5.8v9c-1.8-1.2-3.7-1.4-5.5-.8zM13.5 3.5c-1.8-.6-3.7-.4-5.5.8v9c1.8-1.2 3.7-1.4 5.5-.8z" />
    </>
  ),
} satisfies Record<string, ReactNode>;

export type IconName = keyof typeof paths;

export function Icon({
  name,
  size = 16,
  strokeWidth = 1.6,
  className,
}: {
  name: IconName;
  size?: number;
  strokeWidth?: number;
  className?: string;
}) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth={strokeWidth}
      strokeLinecap="round"
      strokeLinejoin="round"
      className={className}
      aria-hidden="true"
    >
      {paths[name]}
    </svg>
  );
}

/** The logo tile: the deployment's own mark when it has one, the stock arch on the tube otherwise. `brand`
 *  overrides the deployment's, for a preview of values not saved yet. */
export function Logo({ small = false, brand }: { small?: boolean; brand?: StatusBrand }) {
  const deployment = useBrand();
  const shown = brand ?? deployment;
  const size = small ? 16 : 18;
  if (hasAsset(shown, "mark")) {
    return (
      <span className={small ? "logo small has-mark" : "logo has-mark"}>
        <img src={brandAssetUrl("mark", shown.revision)} alt="" />
      </span>
    );
  }
  return (
    <span className={small ? "logo small" : "logo"}>
      <svg width={size} height={size} viewBox="0 0 16 16" fill="none" stroke="#ffffff" strokeWidth="1.8" strokeLinecap="round">
        {paths.logo}
      </svg>
    </span>
  );
}
