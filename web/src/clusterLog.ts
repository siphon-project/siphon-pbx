// What the System > Logs view has to work out about a log that spans a cluster: keeping the lines it has
// already read, adding what a follow read brings and what a page of older lines brings, and saying in words
// which nodes could not be read. It is all here rather than in the component because the part that can be
// wrong without anyone noticing is a line shown twice, a line lost at a node's restart, or a node that
// vanished from the page without a word.

import type { ClusterLog, LogRecord, NodeLogReading, UnreachableNode } from "./api/types";

/** The most lines kept on screen. Older ones fall off the top; the server's cursor is not affected. */
export const MAX_KEPT_LINES = 5_000;

/** What the view holds of one log between reads. */
export interface LogView<Detail> {
  /** Oldest first, across nodes. */
  records: LogRecord[];
  nodes: NodeLogReading<Detail>[];
  /** From the latest read only: a node that answered last time is not still marked down. */
  unreachable: UnreachableNode[];
  /** Nodes that restarted since the view began, kept so the notice stays after the read that saw it. */
  restarted: string[];
  /** Nodes that may have logged more than one page between two reads. */
  gaps: string[];
  /** The cursor for the page before the oldest line held; null when no node has more. */
  older: string | null;
  /** The cursor to follow from. */
  newest: string;
}

/** The view a first page makes. */
export function startView<Detail>(page: ClusterLog<Detail>): LogView<Detail> {
  return {
    records: page.records,
    nodes: page.nodes,
    unreachable: page.unreachable,
    restarted: page.restarted,
    gaps: page.gaps,
    older: page.older,
    newest: page.newest ?? "",
  };
}

/** A line's identity: a node's own number alone repeats after its restart, so the time is part of it. */
function key(record: LogRecord): string {
  return `${record.node}\u0000${record.seq}\u0000${record.timestamp_ms}`;
}

/** Oldest first by time, each node's own order kept when two lines share a millisecond. */
function byTime(records: LogRecord[]): LogRecord[] {
  return records
    .map((record, index) => ({ record, index }))
    .sort((a, b) => a.record.timestamp_ms - b.record.timestamp_ms || a.index - b.index)
    .map(({ record }) => record);
}

function withoutDuplicates(held: LogRecord[], incoming: LogRecord[]): LogRecord[] {
  const seen = new Set(held.map(key));
  return incoming.filter((record) => !seen.has(key(record)));
}

function union(first: string[], second: string[]): string[] {
  return [...new Set([...first, ...second])];
}

/** The view after a follow read (`after` the view's cursor): the new lines added, what the read said about
 *  the nodes taken as current. A line already held is not added again. */
export function followed<Detail>(view: LogView<Detail>, page: ClusterLog<Detail>): LogView<Detail> {
  const added = withoutDuplicates(view.records, page.records);
  const records = byTime([...view.records, ...added]).slice(-MAX_KEPT_LINES);
  return {
    records,
    nodes: page.nodes.length > 0 ? page.nodes : view.nodes,
    unreachable: page.unreachable,
    restarted: union(view.restarted, page.restarted),
    gaps: union(view.gaps, page.gaps),
    older: view.older,
    newest: page.newest ?? view.newest,
  };
}

/** The view after the page before it (`before` the view's older cursor) is read: those lines go above. The
 *  follow cursor does not move, because an older page has none. */
export function withOlder<Detail>(view: LogView<Detail>, page: ClusterLog<Detail>): LogView<Detail> {
  const added = withoutDuplicates(view.records, page.records);
  return {
    ...view,
    records: byTime([...added, ...view.records]).slice(-MAX_KEPT_LINES),
    unreachable: page.unreachable,
    restarted: union(view.restarted, page.restarted),
    older: page.older,
  };
}

/** Every node the log knows of, for the node filter: those that answered and those that did not. */
export function nodeNames<Detail>(view: LogView<Detail> | null): string[] {
  if (!view) return [];
  const names = new Set<string>();
  for (const reading of view.nodes) names.add(reading.node);
  for (const entry of view.unreachable) names.add(entry.node);
  return [...names].sort();
}

/** The notice for a node that did not answer, in words an operator can act on. */
export function unreachableNotice(entry: UnreachableNode): string {
  return `Node ${entry.node} is unreachable, so its lines are not shown (${entry.reason}).`;
}

/** The notice for nodes that restarted since the view began. Empty when none did. */
export function restartedNotice(nodes: string[]): string {
  if (nodes.length === 0) return "";
  const who = nodes.length === 1 ? `Node ${nodes[0]} has` : `Nodes ${nodes.join(", ")} have`;
  return `${who} restarted since this page was opened, so its log started over from its restart.`;
}

/** The notice for nodes that logged more between two reads than one page holds. Empty when none did. */
export function gapNotice(nodes: string[]): string {
  if (nodes.length === 0) return "";
  const who = nodes.length === 1 ? `Node ${nodes[0]}` : `Nodes ${nodes.join(", ")}`;
  return `${who} logged more than one read holds, so some lines between two refreshes are missing.`;
}
