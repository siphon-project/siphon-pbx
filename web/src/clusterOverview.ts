// What the System Overview says about the cluster, worked out before anything is drawn.
//
// The page used to head itself "siphon-pbx X, schema N" from the one node that answered, which in a cluster
// quietly describes a single node. Everything that decides what the header says, which nodes are a problem
// and what colour a state is drawn in is here, where it can be tested against JSON the server really sent.

import type { ClusterNode, ClusterOverview, NodeHere, PbxSystem, Reading } from "./api/types";
import { readingState, uptime, type Tone } from "./system";

/** The header's note. A single node reads as it always did, plus its own name. A cluster states the
 *  release and schema it runs, or the mismatch, and names the node that answered either way. */
export function headerNote(overview: Reading<ClusterOverview> | null, pbx: PbxSystem | null): string | undefined {
  if (overview !== null && readingState(overview) === "read") {
    const cluster = overview.value as ClusterOverview;
    const served = `answered by ${cluster.serving_node}`;
    if (!cluster.clustered) {
      return `siphon-pbx ${cluster.release}, schema ${cluster.schema_version}, ${served}`;
    }
    const live = cluster.nodes.filter((node) => node.status !== "down");
    const nodes = `${live.length} node${live.length === 1 ? "" : "s"}`;
    if (cluster.mismatch) {
      return `${nodes} run different builds (${mismatchSummary(cluster)}), ${served}`;
    }
    return `${nodes} on siphon-pbx ${cluster.release}, schema ${cluster.schema_version}, ${served}`;
  }
  // The cluster could not be read: say what the one node that answered runs, and that it is only that.
  return pbx ? `siphon-pbx ${pbx.release}, schema ${pbx.schema_version}, this node only` : undefined;
}

/** `releases 1.0.14 and 1.0.15, schemas 129 and 130`: only the dimensions that differ. */
export function mismatchSummary(cluster: ClusterOverview): string {
  const mismatch = cluster.mismatch;
  if (mismatch === null) return "";
  const parts: string[] = [];
  if (mismatch.releases.length > 1) parts.push(`releases ${mismatch.releases.join(" and ")}`);
  if (mismatch.schema_versions.length > 1) {
    parts.push(`schemas ${mismatch.schema_versions.join(" and ")}`);
  }
  return parts.join(", ");
}

/** The nodes that are a problem: down first, then the ones that did not answer. */
export function troubled(cluster: ClusterOverview): ClusterNode[] {
  return [
    ...cluster.nodes.filter((node) => node.status === "down"),
    ...cluster.nodes.filter((node) => node.status === "unreachable"),
  ];
}

/** The tone a node's status is drawn in. Red for a node that is not there, amber for one that is there and
 *  silent; neither is the accent orange. */
export function statusTone(node: ClusterNode): Tone {
  if (node.status === "down") return "crit";
  if (node.status === "unreachable") return "warn";
  return "ok";
}

/** The word on a node's status pill. */
export function statusWord(node: ClusterNode): string {
  if (node.status === "down") return "down";
  if (node.status === "unreachable") return "not answering";
  return "up";
}

/** Whole seconds between two ISO timestamps, or null when either is missing or unreadable. Measured to the
 *  server's reading time rather than the browser's clock, so a skewed laptop does not age a node. */
export function secondsBetween(from: string | null, to: string): number | null {
  if (from === null) return null;
  const start = Date.parse(from);
  const end = Date.parse(to);
  if (Number.isNaN(start) || Number.isNaN(end)) return null;
  return Math.max(0, Math.round((end - start) / 1000));
}

/** How long a node's process has been up. A node that is down is not up, so it has none. */
export function nodeUptime(node: ClusterNode, readAt: string): string {
  if (node.status === "down") return "—";
  return uptime(secondsBetween(node.started_at, readAt));
}

/** How long since a node's last heartbeat. */
export function heartbeatAge(node: ClusterNode, readAt: string): string {
  const seconds = secondsBetween(node.last_seen, readAt);
  return seconds === null ? "—" : `${uptime(seconds)} ago`;
}

/** What a node's siphon-sip is doing, in one word and a tone, or null when the node did not say. */
export function sipState(here: NodeHere | null): { word: string; tone: Tone } | null {
  if (here === null) return null;
  const health = readingState(here.sip.health);
  if (health === "not-configured") return { word: "not configured", tone: "idle" };
  if (health === "unavailable") return { word: "not answering", tone: "crit" };
  if (readingState(here.sip.draining) === "read" && here.sip.draining.value === true) {
    return { word: "draining", tone: "warn" };
  }
  return { word: "ready", tone: "ok" };
}

/** What a node's siphon-rtp is doing, in one word and a tone, or null when the node did not say. */
export function mediaState(here: NodeHere | null): { word: string; tone: Tone } | null {
  if (here === null) return null;
  const state = readingState(here.media);
  if (state === "not-configured") return { word: "not configured", tone: "idle" };
  if (state === "unavailable") return { word: "not answering", tone: "crit" };
  const engine = here.media.value as NonNullable<typeof here.media.value>;
  if (!engine.alive) return { word: "down", tone: "crit" };
  if (engine.draining) return { word: "draining", tone: "warn" };
  if (!engine.ready) return { word: "not ready", tone: "warn" };
  return { word: "ready", tone: "ok" };
}

/** siphon-sip's release as a node reports it, or why there is none. */
export function sipVersion(here: NodeHere | null): string {
  if (here === null) return "—";
  return readingState(here.sip.version) === "read" ? (here.sip.version.value as string) : "—";
}
