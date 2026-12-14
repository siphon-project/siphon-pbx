// What the System view has to work out before it can draw anything: reading a number out of siphon-sip's
// snapshot without turning a null into a zero, turning a series into a line with its gaps still in it, and
// putting a tone on a value.
//
// It is all here rather than inside the components because this is the part that can be wrong in a way
// nobody notices. A tile that shows 0 where the answer is "nothing measured this" reads as healthy.

import type {
  Ban,
  Labelled,
  NodeProblem,
  NodeResult,
  OperatorTrunkRegistration,
  Point,
  Reading,
} from "./api/types";
import { intlTag } from "./i18n";

/** The three states a component's reading can be in, as one word the view switches on. */
export type ReadingState = "not-configured" | "unavailable" | "read";

/** Which of the three states a reading is in. Read in this order on purpose: a component nobody configured
 *  is not down, so `configured` is asked first and an absent value alone never means a failure. */
export function readingState<T>(reading: Reading<T>): ReadingState {
  if (!reading.configured) return "not-configured";
  if (reading.unavailable !== null || reading.value === null) return "unavailable";
  return "read";
}

/** A number out of siphon-sip's snapshot, by a dotted path, or null.
 *
 *  **Null and missing are both null, and neither is zero.** siphon-sip serialises a subsystem this
 *  deployment does not run as null rather than as a zero, deliberately, so that an idle subsystem and an
 *  absent one are different answers. Anything that is not a finite number — a null, a missing key, a
 *  string, an object — comes back as null so the caller draws "no data". */
export function metricAt(snapshot: unknown, path: string): number | null {
  let here: unknown = snapshot;
  for (const key of path.split(".")) {
    if (here === null || typeof here !== "object") return null;
    here = (here as Record<string, unknown>)[key];
  }
  return typeof here === "number" && Number.isFinite(here) ? here : null;
}

/** A value out of siphon-sip's snapshot that is not a number: a map of counts by label, an object, a
 *  string. Null when the key is absent or null, which is the distinction the caller has to keep. */
export function valueAt(snapshot: unknown, path: string): unknown {
  let here: unknown = snapshot;
  for (const key of path.split(".")) {
    if (here === null || typeof here !== "object") return null;
    here = (here as Record<string, unknown>)[key];
  }
  return here ?? null;
}

/** Whether siphon-sip answered with its degraded snapshot, which carries five keys and no counters.
 *
 *  It is the shape a node gives before its metrics registry exists. Told apart by the one field that only
 *  that shape has, rather than by counting keys, so a future key does not change the answer. */
export function metricsAreUninitialised(snapshot: unknown): boolean {
  return valueAt(snapshot, "metrics") === "uninitialized";
}

/** A count for a tile: the number, or the em dash that means nothing measured it.
 *
 *  A separate word for the absent case rather than a zero, because that is the whole point. */
export function count(value: number | null): string {
  return value === null ? "—" : value.toLocaleString(intlTag());
}

/** A per-mille gauge as a percentage, or nothing. siphon-rtp reports load and CPU in thousandths. */
export function permille(value: number | null): string {
  return value === null ? "—" : `${(value / 10).toFixed(1)}%`;
}

/** How long something has been up, in the largest two units that say anything. */
export function uptime(seconds: number | null): string {
  if (seconds === null || seconds < 0) return "—";
  const days = Math.floor(seconds / 86400);
  const hours = Math.floor((seconds % 86400) / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  if (days > 0) return `${days}d ${hours}h`;
  if (hours > 0) return `${hours}h ${minutes}m`;
  if (minutes > 0) return `${minutes}m ${seconds % 60}s`;
  return `${seconds}s`;
}

/** Seconds left on a ban, for the row that offers to lift it. */
export function remaining(seconds: number): string {
  if (seconds <= 0) return "expiring";
  const minutes = Math.floor(seconds / 60);
  if (minutes >= 60) return `${Math.floor(minutes / 60)}h ${minutes % 60}m left`;
  if (minutes > 0) return `${minutes}m left`;
  return `${seconds}s left`;
}

/** The tone a log level is drawn in. */
export function levelTone(level: string): "crit" | "warn" | "idle" {
  const upper = level.toUpperCase();
  if (upper === "ERROR") return "crit";
  if (upper === "WARN") return "warn";
  return "idle";
}

/** The tones a pill can be drawn in, which are the ones `app.css` defines. */
export type Tone = "ok" | "warn" | "crit" | "idle" | "live";

/** The tone one rung leg of a live call is drawn in.
 *
 *  `answered` is the good outcome and `failed` the bad one. `unknown` is siphon-sip saying its status vector
 *  was shorter than its branch list, which is neither of those, so it is drawn as neither rather than being
 *  rounded into a failure. */
export function branchTone(status: string): Tone {
  switch (status) {
    case "answered":
      return "ok";
    case "ringing":
    case "trying":
      return "live";
    case "failed":
      return "crit";
    case "cancelled":
      return "warn";
    default:
      return "idle";
  }
}

/** The tone a live call's own state is drawn in. */
export function callTone(state: string): Tone {
  if (state === "answered") return "ok";
  if (state === "terminated") return "idle";
  return "live";
}

/** One stretch of a line: consecutive points that all have a value.
 *
 *  A gap in the data is a gap in the line. Prometheus reports one as a null, and joining across it would
 *  draw a straight run between two measurements with nothing measured in between — which is a claim about
 *  a period nobody sampled. */
export interface Stretch {
  points: { x: number; y: number }[];
}

/** A series laid out for drawing: its stretches, and the ceiling the y axis was scaled to. */
export interface Line {
  stretches: Stretch[];
  /** What the top of the box means. At least 1, so a flat zero draws along the bottom rather than dividing
   *  by nothing. */
  ceiling: number;
  /** How many points had a value. Zero means there is nothing to draw, which the caller says outright. */
  measured: number;
}

/** Lay a series out in a `width` by `height` box, oldest on the left.
 *
 *  Scaled from zero to the largest value rather than from the smallest: these are counts and rates, so the
 *  distance from zero is the thing being read, and a window whose values are all near each other must not
 *  be stretched into a dramatic-looking line. */
export function line(points: Point[], width: number, height: number): Line {
  const measured = points.filter((point) => point.value !== null).length;
  const ceiling = Math.max(1, ...points.map((point) => point.value ?? 0));
  const stretches: Stretch[] = [];
  let current: { x: number; y: number }[] = [];
  const step = points.length > 1 ? width / (points.length - 1) : 0;
  points.forEach((point, index) => {
    if (point.value === null) {
      if (current.length > 0) stretches.push({ points: current });
      current = [];
      return;
    }
    current.push({
      x: Number((index * step).toFixed(2)),
      y: Number((height - (point.value / ceiling) * height).toFixed(2)),
    });
  });
  if (current.length > 0) stretches.push({ points: current });
  return { stretches, ceiling, measured };
}

/** One stretch as an SVG `points` attribute. A stretch of one point is given a second point beside it, so
 *  a single measurement is a visible mark rather than nothing: a `polyline` of one point draws nothing. */
export function polyline(stretch: Stretch): string {
  const [first] = stretch.points;
  const points =
    first !== undefined && stretch.points.length === 1
      ? [first, { x: first.x + 0.75, y: first.y }]
      : stretch.points;
  return points.map((point) => `${point.x},${point.y}`).join(" ");
}

/** The largest value in a series, for the label above the line. Null when nothing was measured. */
export function peak(points: Point[]): number | null {
  const values = points.map((point) => point.value).filter((value): value is number => value !== null);
  return values.length === 0 ? null : Math.max(...values);
}

/** A rate as the view prints it: two decimals under ten, none over, so a small rate is still readable. */
export function rate(value: number | null): string {
  if (value === null) return "—";
  return value >= 10 ? Math.round(value).toLocaleString(intlTag()) : value.toLocaleString(intlTag(), { minimumFractionDigits: 2, maximumFractionDigits: 2 });
}

/** A log record's time, as hours, minutes and seconds in the browser's own zone. A log is read against the
 *  clock on the wall, so this is deliberately not the organisation's configured zone. */
export function logTime(timestampMs: number): string {
  return new Date(timestampMs).toLocaleTimeString(intlTag(), { hour12: false });
}

// ---- Across the cluster ----
//
// Registrations, live calls and blocked sources are read from every node's siphon-sip, so each row names its
// node and a node that contributed nothing is named too. These are the rules the view applies to that, kept
// here so they can be tested against what the server really sends.

/** The notice for the nodes that contributed nothing to a reading, or null when every node did.
 *
 *  Always names the node and says why: a view that covers the cluster and silently covers less is worse than
 *  one that says so. */
export function unreachableNotice(problems: NodeProblem[]): string | null {
  if (problems.length === 0) return null;
  const named = problems.map((problem) => `node ${problem.node}: ${problem.reason}`);
  return `Not every node could be read, so what follows may be missing rows. ${named.join("; ")}.`;
}

/** One blocked source, and every node that holds the block. */
export interface BanHolders {
  ip: string;
  holders: { node: string; expires_remaining: number }[];
}

/** The blocked sources merged by address, in the order each address first appears.
 *
 *  A block is held by the node that saw the failures, so one address may be blocked on several. Lifting it
 *  goes to every node whichever row is pressed, which is why the rows are shown by address with the nodes
 *  that hold it beside them. */
export function bansByAddress(rows: Labelled<Ban>[]): BanHolders[] {
  const merged: BanHolders[] = [];
  for (const row of rows) {
    let entry = merged.find((candidate) => candidate.ip === row.ip);
    if (!entry) {
      entry = { ip: row.ip, holders: [] };
      merged.push(entry);
    }
    entry.holders.push({ node: row.node, expires_remaining: row.expires_remaining });
  }
  return merged;
}

/** What one node's part of an action says, in words. */
export function outcomeWords(result: NodeResult): string {
  const detail = result.message ? ` (${result.message})` : "";
  switch (result.outcome) {
    case "done":
      return "done";
    case "not_found":
      return "does not hold it";
    case "gone":
      return "it had already ended";
    case "failed":
      return `refused it${detail}`;
    case "node_unreachable":
      return `could not be reached${detail}`;
    case "not_configured":
      return "has no siphon-sip admin API configured";
  }
}

/** What an action did, per node, for the line shown once it is over.
 *
 *  An action on one node says only what was done, as it always has. With several nodes it says which took it
 *  and what each of the others said, so "lifted" is never claimed for a node it did not reach. */
export function actionSummary(what: string, nodes: NodeResult[]): string {
  if (nodes.length <= 1) return what;
  const took = nodes.filter((node) => node.outcome === "done").map((node) => node.node);
  const others = nodes
    .filter((node) => node.outcome !== "done")
    .map((node) => `node ${node.node} ${outcomeWords(node)}`);
  const head = took.length > 0 ? `${what} on ${took.join(", ")}` : what;
  return others.length > 0 ? `${head}; ${others.join("; ")}` : head;
}

/** The tone a trunk's outbound registration state is drawn in. */
export function trunkStateTone(state: OperatorTrunkRegistration["state"]): Tone {
  if (state === "registered") return "ok";
  if (state === "failed") return "crit";
  return "idle";
}
