// The pieces the System view is built from: the three-state reading, a number that can be absent, and a
// line with its gaps still in it.
//
// They are here rather than in the page because each carries one rule the page must not be free to break.
// A reading has three states and not two. A number that nothing measured shows an em dash and never a
// zero. A series with no measurements in it says so instead of drawing a flat line along the bottom.

import type { ReactNode } from "react";
import type { Clustered, Labelled, Point, Reading } from "../api/types";
import { Icon } from "../components/Icon";
import {
  count,
  line,
  peak,
  polyline,
  rate,
  readingState,
  unreachableNotice,
  type Tone,
} from "../system";

/** What a component's reading looks like, in whichever of its three states it is in.
 *
 *  `notConfigured` is what to say when siphon-pbx was given no address for the component: that is not the
 *  component being down, and it is the normal state of a stack running without the telephony layer. An
 *  unavailable reading shows the reason siphon-pbx gave, verbatim, because it is the only thing that says
 *  whether the component is down, refused the token or answered something unreadable. */
export function Reads<T>({
  reading,
  notConfigured,
  children,
}: {
  reading: Reading<T>;
  /** What to say when nothing is configured for the component. `null` renders nothing at all, for a second
   *  reading of a component whose first one has already explained it: three notices saying the same thing
   *  is worse than one. */
  notConfigured: ReactNode;
  children: (value: T) => ReactNode;
}) {
  const state = readingState(reading);
  if (state === "not-configured") {
    if (notConfigured === null) return null;
    return (
      <div className="notice info">
        <Icon name="settings" />
        <span>{notConfigured}</span>
      </div>
    );
  }
  if (state === "unavailable") {
    return (
      <div className="notice warn">
        <Icon name="warning" />
        <span>{reading.unavailable ?? "it could not be read, and gave no reason"}</span>
      </div>
    );
  }
  // `readingState` has already ruled out a null value, so this cast is the type system catching up with a
  // check that has happened rather than an assumption.
  return <>{children(reading.value as T)}</>;
}

/** A reading across every node: [`Reads`] for the rows, and above them a notice for each node that
 *  contributed nothing.
 *
 *  The notice is the point. A view that covers the cluster and quietly covers less is worse than one that says
 *  so, so a node that did not answer, or whose siphon-sip could not be read, is named here beside the rows of
 *  the nodes that did. When no node could be read at all `Reads` already says why, so it is not said twice. */
export function ClusterReads<T>({
  reading,
  notConfigured,
  children,
}: {
  reading: Clustered<T>;
  notConfigured: ReactNode;
  children: (rows: Labelled<T>[]) => ReactNode;
}) {
  const notice = readingState(reading) === "read" ? unreachableNotice(reading.unreachable) : null;
  return (
    <>
      {notice ? (
        <div className="notice warn" role="status">
          <Icon name="warning" />
          <span>{notice}</span>
        </div>
      ) : null}
      <Reads reading={reading} notConfigured={notConfigured}>
        {children}
      </Reads>
    </>
  );
}

/** The node a row belongs to, shown beside it. */
export function NodeChip({ node }: { node: string }) {
  return (
    <span className="chip mono" title={`held by node ${node}`}>
      {node}
    </span>
  );
}

/** One number, with the unit it is in, showing an em dash where nothing measured it.
 *
 *  The em dash is load-bearing: siphon-sip writes null for a subsystem this deployment does not run and the
 *  media engine withholds its CPU gauge until it has a sample, both deliberately, so that an idle thing and
 *  an absent one are different answers. A zero here would erase that. */
export function Metric({
  label,
  value,
  note,
}: {
  label: string;
  value: string;
  /** What the number means, or why there is none, on the row under it. */
  note?: string;
}) {
  const absent = value === "—";
  return (
    <div className="metric">
      <span className="metric-label">{label}</span>
      <span className={absent ? "metric-value faint" : "metric-value mono"}>{value}</span>
      {note ? <span className="metric-note">{note}</span> : null}
    </div>
  );
}

/** A row of numbers. */
export function Metrics({ children }: { children: ReactNode }) {
  return <div className="metrics">{children}</div>;
}

/** A small pill saying one word about something's state. */
export function State({ tone, children }: { tone: Tone; children: ReactNode }) {
  return <span className={`pill ${tone}`}>{children}</span>;
}

/** One series over a window, drawn as a line with its gaps left as gaps.
 *
 *  Hand-drawn SVG rather than a charting library: the UI has no chart anywhere and a PBX that must work
 *  air-gapped does not gain a dependency for one polyline. `preserveAspectRatio="none"` lets the box be any
 *  width the panel is, which is what a sparkline wants. */
export function Line({
  points,
  unit,
  label,
}: {
  points: Point[];
  unit: string;
  label: string;
}) {
  const width = 320;
  const height = 48;
  const laid = line(points, width, height);
  return (
    <div className="graph">
      <div className="graph-head">
        <span className="metric-label">{label}</span>
        <span className="faint" style={{ fontSize: 11.5 }}>
          {laid.measured === 0 ? "nothing measured" : `peak ${rate(peak(points))} ${unit}`}
        </span>
      </div>
      {laid.measured === 0 ? (
        // Said outright rather than drawn as a line along the bottom, which would read as a measured zero.
        <div className="graph-empty faint">No data for this window</div>
      ) : (
        <svg
          className="graph-line"
          viewBox={`0 0 ${width} ${height}`}
          preserveAspectRatio="none"
          role="img"
          aria-label={`${label}, peak ${rate(peak(points))} ${unit}`}
        >
          {laid.stretches.map((stretch, index) => (
            <polyline
              key={index}
              points={polyline(stretch)}
              fill="none"
              stroke="var(--accent)"
              strokeWidth={1.5}
              strokeLinejoin="round"
              strokeLinecap="round"
              vectorEffect="non-scaling-stroke"
            />
          ))}
        </svg>
      )}
    </div>
  );
}

/** A map of counts by label, as siphon-sip sends several of them: connections by transport, requests by
 *  method. Null and an empty map are different and are drawn differently. */
export function ByLabel({ value, empty }: { value: unknown; empty: string }) {
  if (value === null || typeof value !== "object" || Array.isArray(value)) {
    return <span className="faint">—</span>;
  }
  const rows = Object.entries(value as Record<string, unknown>)
    .filter(([, amount]) => typeof amount === "number" && Number.isFinite(amount))
    .sort(([left], [right]) => left.localeCompare(right));
  if (rows.length === 0) return <span className="faint">{empty}</span>;
  return (
    <span className="by-label">
      {rows.map(([name, amount]) => (
        <span key={name} className="chip">
          {name}
          <b className="mono">{count(Math.round(amount as number))}</b>
        </span>
      ))}
    </span>
  );
}
